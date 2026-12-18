mod application;
mod body;
mod http;

use crate::{
    network::Network,
    request::ClientKey,
    session::{Publishers, Session},
    Error,
};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use openpilot_params::Params;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{watch, Mutex},
    task::JoinSet,
};

struct SessionHandle {
    identifier: String,
    client_key: ClientKey,
    road: bool,
    value: Mutex<Session>,
}

type Sessions = Vec<Rc<SessionHandle>>;
#[derive(Clone, Copy)]
pub struct Profile {
    pub carrot: bool,
    pub debug: bool,
}

struct Application {
    carrot: bool,
    debug: bool,
    network: Network,
    streams: RefCell<Sessions>,
    stream_lock: Mutex<()>,
    publishers: RefCell<Publishers>,
    params: Option<Params>,
    active: Cell<Option<bool>>,
    shutting_down: Cell<bool>,
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    remote: std::net::SocketAddr,
    app: Rc<Application>,
    mut shutdown: watch::Receiver<bool>,
) {
    let handler = service_fn(move |request| {
        let app = Rc::clone(&app);
        async move { app.handle(request, remote).await }
    });
    let mut connection =
        std::pin::pin!(hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), handler));
    let result = tokio::select! {
        result = &mut connection => result,
        result = shutdown.changed() => { if let Err(error) = result { eprintln!("WebRTC shutdown notification failed: {error}"); } connection.as_mut().graceful_shutdown(); connection.await },
    };
    if let Err(error) = result {
        eprintln!("WebRTC HTTP connection failed: {error}");
    }
}

/// Runs the native source-owned HTTP, peer and IPC event loops.
///
/// # Errors
/// Returns startup, listener or signal initialization failures.
pub async fn serve(host: &str, port: u16, profile: Profile, network: Network) -> Result<(), Error> {
    let app = Rc::new(Application::new(profile, network)?);
    let listener = TcpListener::bind((host, port)).await?;
    println!("webrtcd listening {}", listener.local_addr()?);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let (shutdown, notification) = watch::channel(false);
    let mut background = JoinSet::new();
    let maintenance = Rc::clone(&app);
    background.spawn_local(async move { maintenance.maintain().await });
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, remote) = accepted?;
                connections.spawn_local(serve_connection(stream, remote, Rc::clone(&app), notification.clone()));
            },
            signal = tokio::signal::ctrl_c() => { signal?; break; },
            _ = terminate.recv() => break,
            joined = connections.join_next(), if !connections.is_empty() => { if let Some(Err(error)) = joined { eprintln!("WebRTC HTTP worker failed: {error}"); } },
        }
    }
    drop(listener);
    if let Err(error) = shutdown.send(true) {
        eprintln!("WebRTC HTTP shutdown notification failed: {error}");
    }
    background.abort_all();
    while let Some(result) = background.join_next().await {
        if let Err(error) = result {
            if !error.is_cancelled() {
                eprintln!("WebRTC maintenance failed: {error}");
            }
        }
    }
    app.shutdown().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while !connections.is_empty() {
        match tokio::time::timeout_at(deadline, connections.join_next()).await {
            Ok(Some(Err(error))) => eprintln!("WebRTC HTTP worker failed during shutdown: {error}"),
            Ok(Some(Ok(())) | None) => {}
            Err(_) => {
                connections.abort_all();
                break;
            }
        }
    }
    Ok(())
}

/// Resolves the explicit CPU affinity override for WebRTC.
///
/// Matches `origin/main` (`openpilot/system/webrtc/webrtcd.py` and
/// `openpilot/system/manager/process_config.py`):
/// - `NotCar` `webrtcd` (`carrot == false`) does not set an explicit core mask;
///   on AGNOS it inherits `openpilot-manager`'s `taskset -c 0-3` pool.
/// - `ssikssik_webrtcd` (`carrot == true`) pins to `CARROT_VISION_WEBRTC_CORES`
///   (default `0,1,2`) on `/TICI`.
fn affinity_cores(carrot: bool, configured: Option<&str>) -> Result<Option<Vec<usize>>, Error> {
    if !carrot {
        return Ok(None);
    }
    let configured = configured.unwrap_or("0,1,2");
    let mut cores = Vec::new();
    for core in configured.split(',').filter(|core| {
        !core
            .trim_matches(|value: char| {
                value.is_whitespace() || matches!(value, '\u{1c}'..='\u{1f}')
            })
            .is_empty()
    }) {
        let text = core.trim();
        if text
            .chars()
            .any(|value| !value.is_numeric() && !matches!(value, '+' | '-' | '_'))
            || text.chars().filter(|value| value.is_numeric()).count() > 4300
        {
            return Err(Error::Contract("invalid ssikssik Vision CPU affinity"));
        }
        let parsed = openpilot_runtime_core::python_float::parse(text)
            .ok_or(Error::Contract("invalid ssikssik Vision CPU affinity"))?;
        cores.push(
            num_traits::ToPrimitive::to_usize(&parsed)
                .ok_or(Error::Contract("ssikssik Vision CPU affinity out of range"))?,
        );
    }
    Ok((!cores.is_empty()).then_some(cores))
}

fn affinity(carrot: bool) -> Result<(), Error> {
    let configured = std::env::var("CARROT_VISION_WEBRTC_CORES").ok();
    let Some(cores) = affinity_cores(carrot, configured.as_deref())? else {
        return Ok(());
    };
    if !std::path::Path::new("/TICI").is_file() {
        return Ok(());
    }
    let mut set = nix::sched::CpuSet::new();
    for core in cores {
        set.set(core)?;
    }
    nix::sched::sched_setaffinity(nix::unistd::Pid::from_raw(0), &set)?;
    Ok(())
}

fn runtime_network(carrot: bool, loopback: bool) -> Network {
    // Local peer tests must not advertise external interfaces or contact STUN.
    if loopback {
        Network::owned(vec![std::net::Ipv4Addr::LOCALHOST.into()], None)
    } else if carrot {
        // Match ssikssik Vision's host-only browser ICE policy (LAN or Tailscale).
        // Default STUN gathering can exhaust the web proxy's five-second deadline.
        Network::host_only()
    } else {
        Network::for_runtime()
    }
}

/// Executes the standalone original daemon CLI and native local event loop.
///
/// # Errors
/// Returns argument, runtime or server startup failures.
pub fn entrypoint(carrot: bool) -> Result<(), Error> {
    let mut host = "0.0.0.0".to_owned();
    let mut port = 5001;
    let mut debug = false;
    let mut loopback = false;
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--host" => host = args.next().ok_or(Error::Contract("missing host"))?,
            "--port" => {
                port = args
                    .next()
                    .ok_or(Error::Contract("missing port"))?
                    .parse()
                    .map_err(|_| Error::Contract("invalid port"))?;
            }
            "--debug" => debug = true,
            "--loopback" => loopback = true,
            "--help" | "-h" => {
                println!("Usage: webrtcd [--host HOST] [--port PORT] [--debug] [--loopback]");
                return Ok(());
            }
            _ => return Err(Error::Contract("unknown argument")),
        }
    }
    if let Err(error) = affinity(carrot) {
        eprintln!("WebRTC ssikssik Vision affinity failed: {error}");
    }
    if loopback {
        host = "127.0.0.1".to_owned();
    }
    let network = runtime_network(carrot, loopback);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    tokio::task::LocalSet::new().block_on(
        &runtime,
        serve(&host, port, Profile { carrot, debug }, network),
    )
}

#[cfg(test)]
mod tests {
    use super::{affinity_cores, runtime_network};

    #[test]
    fn only_carrot_or_loopback_disables_external_stun() {
        assert_eq!(runtime_network(true, false).stun_server(), None);
        assert_eq!(
            runtime_network(false, false).stun_server(),
            Some(("stun.l.google.com", 19302))
        );
        assert_eq!(runtime_network(true, true).stun_server(), None);
        assert_eq!(runtime_network(false, true).stun_server(), None);
    }

    #[test]
    fn notcar_webrtcd_inherits_manager_affinity_while_vision_pins_little_cores() {
        assert_eq!(affinity_cores(false, None).ok(), Some(None));
        assert_eq!(affinity_cores(false, Some("0,1")).ok(), Some(None));
        assert_eq!(affinity_cores(false, Some("invalid")).ok(), Some(None));
        assert_eq!(affinity_cores(true, None).ok(), Some(Some(vec![0, 1, 2])));
        assert_eq!(
            affinity_cores(true, Some(" 1, 3 ")).ok(),
            Some(Some(vec![1, 3]))
        );
        assert_eq!(affinity_cores(true, Some(" , ")).ok(), Some(None));
        assert!(affinity_cores(true, Some("bad")).is_err());
        assert!(affinity_cores(true, Some("-1")).is_err());
    }
}
