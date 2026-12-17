use crate::{config::Config, Error};
use openpilot_process_supervision::{CapturedChild, CapturedCommand};
use std::ffi::OsString;
use std::{
    io::{Read, Seek},
    net::Ipv4Addr,
    process::Stdio,
    time::{Duration, Instant},
};

trait ChildControl: Send {
    fn id(&self) -> u32;
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>>;
    fn kill(&mut self) -> std::io::Result<()>;
}

impl ChildControl for CapturedChild {
    fn id(&self) -> u32 {
        self.process.id()
    }
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.process.try_wait()
    }
    fn kill(&mut self) -> std::io::Result<()> {
        self.process.kill()
    }
}

fn wait_for_exit(
    child: &mut dyn ChildControl,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<bool, Error> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        std::thread::sleep(poll_interval.min(deadline.saturating_duration_since(now)));
    }
}

fn kill_and_reap(
    child: &mut dyn ChildControl,
    grace: Duration,
    poll_interval: Duration,
    escalate: &mut dyn FnMut(u32) -> Result<bool, Error>,
) -> Result<(), Error> {
    // Give sudo pppd a brief window to observe pppd's death after killall and exit cleanly.
    if wait_for_exit(child, grace, poll_interval)? {
        return Ok(());
    }
    match child.kill() {
        Ok(()) => {}
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
            ) => {}
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            // Setuid-root sudo cannot be signaled directly by an unprivileged caller;
            // escalate via sudo kill -9 <pid> and tolerate EPERM from Child::kill().
            let _ = escalate(child.id());
        }
        Err(error) => return Err(error.into()),
    }
    let _ = wait_for_exit(child, grace, poll_interval)?;
    Ok(())
}

#[derive(Default)]
pub struct Session {
    process: Option<Box<dyn ChildControl>>,
    pub fails: u32,
    peer: String,
}
impl Session {
    pub fn start(&mut self, config: &Config) -> Result<(), Error> {
        let mut argv: Vec<OsString> = vec![
            config.sudo.clone().into(),
            "pppd".into(),
            config.ppp_port.clone().into(),
        ];
        argv.extend([
            "460800", "noauth", "nodetach", "noipdefault", "usepeerdns", "nodefaultroute", "connect",
            "/usr/sbin/chat -v ABORT 'NO CARRIER' ABORT 'NO DIALTONE' ABORT 'BUSY' ABORT 'NO ANSWER' ABORT 'ERROR' TIMEOUT 5 '' AT OK ATD*99***1# CONNECT ''",
            "lcp-echo-interval", "30", "lcp-echo-failure", "4", "mtu", "1500", "mru", "1500", "novj", "novjccomp",
            "ipcp-accept-local", "ipcp-accept-remote", "nomagic", "user", "\"\"", "password", "\"\"",
        ].into_iter().map(OsString::from));
        self.process = Some(Box::new(command(config, argv)?.spawn_discarded()?));
        self.peer.clear();
        Ok(())
    }
    pub fn kill(&mut self, config: &Config) -> Result<(), Error> {
        self.kill_with(
            Duration::from_millis(500),
            Duration::from_millis(10),
            |args| run(config, args),
        )
    }
    fn kill_with(
        &mut self,
        grace: Duration,
        poll_interval: Duration,
        mut run_sudo: impl FnMut(&[&str]) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let child = self.process.take();
        self.peer.clear();
        let killall_result = run_sudo(&["killall", "-9", "pppd"]);
        if let Some(mut child) = child {
            let reap_result = kill_and_reap(child.as_mut(), grace, poll_interval, &mut |pid| {
                let pid = pid.to_string();
                run_sudo(&["kill", "-9", &pid])
            });
            killall_result?;
            reap_result?;
        } else {
            killall_result?;
        }
        Ok(())
    }
    pub fn has_exited(&mut self) -> Result<bool, Error> {
        match self.process.as_mut() {
            Some(child) => Ok(child.try_wait()?.is_some()),
            None => Ok(false),
        }
    }
    pub fn routes(&mut self, config: &Config, ip: &str, peer: &str) -> Result<bool, Error> {
        if peer.is_empty() || peer == self.peer {
            return Ok(false);
        }
        if ip.parse::<Ipv4Addr>().is_err() || peer.parse::<Ipv4Addr>().is_err() {
            self.kill(config)?;
            return Ok(false);
        }
        cleanup(config)?;
        for args in [
            vec![
                "ip", "route", "add", "default", "via", peer, "dev", "ppp0", "metric", "1000",
            ],
            vec![
                "ip", "route", "add", "default", "via", peer, "dev", "ppp0", "table", "1000",
            ],
            vec!["ip", "rule", "add", "from", ip, "table", "1000"],
        ] {
            if !run(config, &args)? {
                cleanup(config)?;
                self.kill(config)?;
                return Ok(false);
            }
        }
        self.peer = peer.to_owned();
        Ok(true)
    }
    pub fn dns(&mut self, config: &Config, servers: &[String]) -> Result<bool, Error> {
        if servers.is_empty() {
            return Ok(false);
        }
        let mut args = vec!["resolvectl", "dns", "ppp0"];
        args.extend(servers.iter().map(String::as_str));
        if !run(config, &args)? || !run(config, &["resolvectl", "default-route", "ppp0", "yes"])? {
            self.kill(config)?;
            return Ok(false);
        }
        Ok(true)
    }
}
fn command(config: &Config, argv: Vec<OsString>) -> Result<CapturedCommand, Error> {
    Ok(CapturedCommand {
        launcher: config.launcher.clone(),
        cwd: std::env::current_dir()?,
        argv,
    })
}
pub fn run(config: &Config, args: &[&str]) -> Result<bool, Error> {
    let mut argv = vec![config.sudo.clone().into_os_string()];
    argv.extend(args.iter().map(OsString::from));
    Ok(command(config, argv)?
        .spawn_discarded()?
        .process
        .wait()?
        .success())
}
pub fn cleanup(config: &Config) -> Result<(), Error> {
    run(config, &["ip", "route", "del", "default", "dev", "ppp0"])?;
    run(config, &["ip", "route", "flush", "table", "1000"])?;
    while run(config, &["ip", "rule", "del", "table", "1000"])? {}
    run(config, &["resolvectl", "revert", "ppp0"])?;
    Ok(())
}
pub fn interface(config: &Config) -> Result<(String, String), Error> {
    let mut output = tempfile::tempfile()?;
    let mut argv = vec![config.ip.clone().into_os_string()];
    argv.extend(
        ["-4", "addr", "show", "ppp0"]
            .into_iter()
            .map(OsString::from),
    );
    let mut child =
        command(config, argv)?.spawn_redirected(output.try_clone()?.into(), Stdio::null())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while child.process.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            child.process.kill()?;
            child.process.wait()?;
            return Err(
                std::io::Error::new(std::io::ErrorKind::TimedOut, "ip addr timeout").into(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    output.rewind()?;
    let mut text = String::new();
    output.read_to_string(&mut text)?;
    for line in text.lines() {
        let parts: Vec<_> = line.split_whitespace().collect();
        if let Some(index) = parts.iter().position(|part| *part == "inet") {
            let address = |index: usize| {
                parts
                    .get(index + 1)
                    .and_then(|v| v.split('/').next())
                    .unwrap_or_default()
                    .to_owned()
            };
            return Ok((
                address(index),
                parts
                    .iter()
                    .position(|part| *part == "peer")
                    .map(address)
                    .unwrap_or_default(),
            ));
        }
    }
    Ok((String::new(), String::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::ErrorKind,
        os::unix::process::ExitStatusExt,
        process::ExitStatus,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        },
    };

    struct FakeChild {
        pid: u32,
        exited: Arc<AtomicBool>,
        exit_after_polls: Option<usize>,
        polls: usize,
        kill_calls: Arc<AtomicUsize>,
        kill_error: Option<ErrorKind>,
    }

    impl ChildControl for FakeChild {
        fn id(&self) -> u32 {
            self.pid
        }
        fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
            self.polls += 1;
            if self
                .exit_after_polls
                .is_some_and(|limit| self.polls >= limit)
            {
                self.exited.store(true, Ordering::SeqCst);
            }
            if self.exited.load(Ordering::SeqCst) {
                Ok(Some(ExitStatus::from_raw(0)))
            } else {
                Ok(None)
            }
        }
        fn kill(&mut self) -> std::io::Result<()> {
            self.kill_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(kind) = self.kill_error {
                return Err(std::io::Error::new(kind, "simulated kill error"));
            }
            self.exited.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn session_kill_handles_eperm_escalates_via_sudo_and_clears_state() {
        let exited = Arc::new(AtomicBool::new(false));
        let kill_calls = Arc::new(AtomicUsize::new(0));
        let mut session = Session {
            process: Some(Box::new(FakeChild {
                pid: 4242,
                exited: Arc::clone(&exited),
                exit_after_polls: None,
                polls: 0,
                kill_calls: Arc::clone(&kill_calls),
                kill_error: Some(ErrorKind::PermissionDenied),
            })),
            fails: 0,
            peer: "10.64.64.64".into(),
        };
        let mut sudo_calls: Vec<Vec<String>> = Vec::new();
        session
            .kill_with(
                Duration::from_millis(15),
                Duration::from_millis(5),
                |args| {
                    sudo_calls.push(args.iter().map(|arg| (*arg).to_owned()).collect());
                    if args == ["kill", "-9", "4242"] {
                        exited.store(true, Ordering::SeqCst);
                    }
                    Ok(true)
                },
            )
            .unwrap();
        assert_eq!(
            sudo_calls,
            vec![vec!["killall", "-9", "pppd"], vec!["kill", "-9", "4242"]]
        );
        assert_eq!(kill_calls.load(Ordering::SeqCst), 1);
        assert!(exited.load(Ordering::SeqCst));
        assert!(session.process.is_none());
        assert!(session.peer.is_empty());
        assert!(!session.has_exited().unwrap());
    }

    #[test]
    fn session_kill_reaps_child_that_exits_after_killall_without_signaling() {
        let exited = Arc::new(AtomicBool::new(false));
        let kill_calls = Arc::new(AtomicUsize::new(0));
        let mut session = Session {
            process: Some(Box::new(FakeChild {
                pid: 4243,
                exited: Arc::clone(&exited),
                exit_after_polls: Some(2),
                polls: 0,
                kill_calls: Arc::clone(&kill_calls),
                kill_error: Some(ErrorKind::PermissionDenied),
            })),
            fails: 0,
            peer: "10.64.64.64".into(),
        };
        let mut sudo_calls: Vec<Vec<String>> = Vec::new();
        session
            .kill_with(
                Duration::from_millis(50),
                Duration::from_millis(2),
                |args| {
                    sudo_calls.push(args.iter().map(|arg| (*arg).to_owned()).collect());
                    Ok(true)
                },
            )
            .unwrap();
        assert_eq!(sudo_calls, vec![vec!["killall", "-9", "pppd"]]);
        assert_eq!(kill_calls.load(Ordering::SeqCst), 0);
        assert!(exited.load(Ordering::SeqCst));
        assert!(session.process.is_none());
        assert!(session.peer.is_empty());
    }

    #[test]
    fn session_kill_clears_state_even_when_eperm_escalation_cannot_terminate_child() {
        let exited = Arc::new(AtomicBool::new(false));
        let kill_calls = Arc::new(AtomicUsize::new(0));
        let mut session = Session {
            process: Some(Box::new(FakeChild {
                pid: 4244,
                exited: Arc::clone(&exited),
                exit_after_polls: None,
                polls: 0,
                kill_calls: Arc::clone(&kill_calls),
                kill_error: Some(ErrorKind::PermissionDenied),
            })),
            fails: 0,
            peer: "10.64.64.64".into(),
        };
        let mut sudo_calls: Vec<Vec<String>> = Vec::new();
        session
            .kill_with(
                Duration::from_millis(15),
                Duration::from_millis(5),
                |args| {
                    sudo_calls.push(args.iter().map(|arg| (*arg).to_owned()).collect());
                    Ok(args[0] == "killall")
                },
            )
            .unwrap();
        assert_eq!(
            sudo_calls,
            vec![vec!["killall", "-9", "pppd"], vec!["kill", "-9", "4244"]]
        );
        assert_eq!(kill_calls.load(Ordering::SeqCst), 1);
        assert!(session.process.is_none());
        assert!(session.peer.is_empty());
    }
}
