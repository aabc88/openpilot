//! One bounded request per local stream. The daemon holds the USB owner lock
//! before binding. Neither direction carries a profile or provisioning packet.
use super::{approval::Shared, Fault, Request, Service, View};
use openpilot_params::Params;
use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

pub const SOCKET: &str = "/dev/shm/carrot-jetlink.wifi.sock";
const LIMIT: usize = 1024;
const TIMEOUT: Duration = Duration::from_millis(500);

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    issued_ns: u64,
    request: Request,
}

fn check(stream: &UnixStream) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if rustix::net::sockopt::socket_peercred(stream)?.uid != rustix::process::geteuid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_write_timeout(Some(TIMEOUT))
}

fn read(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + TIMEOUT;
    let mut bytes = [0; LIMIT + 1];
    let mut used = 0;
    while used <= LIMIT {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        stream.set_read_timeout(Some(remaining))?;
        let n = stream.read(&mut bytes[used..])?;
        if n == 0 {
            return Ok(bytes[..used].to_vec());
        }
        used += n;
    }
    Err(io::ErrorKind::InvalidData.into())
}

/// Call from a blocking worker, after the HTTP origin, body and parking checks.
pub fn request(request: Request) -> Result<View, Fault> {
    request_issued(request, crate::now_ns())
}

/// Like [`request`], stamped when the HTTP request arrived (`now_ns`), so time
/// spent queued for a blocking worker counts against the command's freshness.
pub fn request_issued(request: Request, issued_ns: u64) -> Result<View, Fault> {
    request_at(Path::new(SOCKET), request, issued_ns)
}

fn request_at(path: &Path, request: Request, issued_ns: u64) -> Result<View, Fault> {
    let bytes = serde_json::to_vec(&Call { issued_ns, request })
    .map_err(|_| Fault::Invalid)?;
    if bytes.len() > LIMIT {
        return Err(Fault::Invalid);
    }
    let exchange = || -> io::Result<Vec<u8>> {
        let mut stream = UnixStream::connect(path)?;
        check(&stream)?;
        stream.write_all(&bytes)?;
        stream.shutdown(Shutdown::Write)?;
        read(&mut stream)
    };
    let reply = exchange().map_err(|_| Fault::Unavailable)?;
    serde_json::from_slice(&reply).map_err(|_| Fault::Unavailable)?
}

impl Service {
    /// Only the daemon owning the corresponding inference socket may call this.
    pub fn bind(path: &Path, params: Params) -> io::Result<Self> {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if !meta.file_type().is_socket() || meta.uid() != rustix::process::geteuid().as_raw() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let shared = Arc::new(Shared::new(params));
        let owner = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("jetlink-wifi".into())
            .spawn(move || {
                while let Some(control) = owner.upgrade() {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if check(&stream).is_err() {
                                continue;
                            }
                            let result = read(&mut stream)
                                .ok()
                                .and_then(|b| serde_json::from_slice::<Call>(&b).ok())
                                .ok_or(Fault::Invalid)
                                .and_then(|call| control.dispatch(call.request, call.issued_ns));
                            if let Ok(bytes) = serde_json::to_vec(&result) {
                                let _ = stream.write_all(&bytes);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            control.check_window();
                            drop(control);
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self(shared))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wifi::{Action, Stage};
    #[test]
    fn local_channel_accepts_only_bounded_public_requests() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("wifi.sock");
        let params = Params::open(root.path(), "d").unwrap();
        params.put_bool(openpilot_ssikssik::USB, true).unwrap();
        params.put_bool("IsOffroad", true).unwrap();
        params.put_bool("IsOnroad", false).unwrap();
        let service = Service::bind(&path, params).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let view = || {
            request_at(
                &path,
                Request {
                    action: Action::View,
                    peer: None,
                },
                crate::now_ns(),
            )
            .unwrap()
        };
        assert_eq!(view().state, Stage::Disconnected);
        let mut session = service.session(Arc::new(|| true));
        session.poll(|_, _| unreachable!(), |_, _| unreachable!());
        assert_eq!(view().state, Stage::Off);
        for body in [
            br#"{"issued_ns":1,"request":{"action":"find","peer":null,"profile":"PRIVATE"}}"#
                .to_vec(),
            vec![b' '; LIMIT + 1],
        ] {
            let mut stream = UnixStream::connect(&path).unwrap();
            stream.write_all(&body).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let response = read(&mut stream).unwrap();
            assert_eq!(
                serde_json::from_slice::<Result<View, Fault>>(&response).unwrap(),
                Err(Fault::Invalid)
            );
        }
        assert_eq!(view().state, Stage::Off);
        // Stamped at HTTP arrival within this USB session, but delivered after
        // the 500 ms window (e.g. queued behind a blocking worker): refused by
        // the age check, not by the session-replacement check, and not run late.
        let issued = crate::now_ns();
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert_eq!(
            request_at(
                &path,
                Request {
                    action: Action::Find,
                    peer: None
                },
                issued,
            ),
            Err(Fault::Expired)
        );
        assert_eq!(view().state, Stage::Off);
        assert_eq!(
            request_at(
                &path,
                Request {
                    action: Action::Find,
                    peer: None
                },
                crate::now_ns(),
            )
            .unwrap()
            .state,
            Stage::Search
        );
        assert_eq!(
            request_at(
                &path,
                Request {
                    action: Action::Stop,
                    peer: None
                },
                crate::now_ns(),
            )
            .unwrap()
            .state,
            Stage::Off
        );
    }
}
