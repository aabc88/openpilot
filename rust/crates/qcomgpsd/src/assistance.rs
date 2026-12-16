use crate::{config::Config, runtime::pause, Error};
use openpilot_logging::{
    producer::Factory,
    record::{Level, Record},
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
pub struct Downloader(Child);
impl Downloader {
    pub fn start(config: &Config) -> Result<Self, Error> {
        Ok(Self(
            Command::new(std::env::current_exe()?)
                .arg("--assistance-worker")
                .arg(serde_json::to_string(config)?)
                .spawn()?,
        ))
    }
    pub fn stop_retrying(&mut self) -> Result<(), Error> {
        if self.0.try_wait()?.is_none() {
            let pid = rustix::process::Pid::from_raw(
                i32::try_from(self.0.id()).map_err(|_| Error::Protocol("downloader PID"))?,
            )
            .ok_or(Error::Protocol("downloader PID zero"))?;
            match rustix::process::kill_process(pid, rustix::process::Signal::USR1) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}
impl Drop for Downloader {
    fn drop(&mut self) {
        if let Err(error) = self.0.kill() {
            eprintln!("qcomgpsd downloader kill: {error}");
        }
        if let Err(error) = self.0.wait() {
            eprintln!("qcomgpsd downloader wait: {error}");
        }
    }
}
pub fn run(config: &Config, stop: &AtomicBool) -> Result<(), Error> {
    if config.assistance.exists() {
        fs::remove_file(&config.assistance)?;
    }
    if let Some(path) = config.alternate.as_ref().filter(|path| path.exists()) {
        fs::copy(path, &config.assistance)?;
    }
    let mut logger = Factory::for_runtime()?.logger();
    let agent = openpilot_http_transport::socket_timeout_agent(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            .max_redirects(30)
            .build(),
        Duration::from_secs(5),
    );
    let download = std::path::PathBuf::from(format!("{}.download", config.assistance.display()));
    while !config.assistance.exists() && !stop.load(Ordering::Relaxed) {
        match agent.get(&config.assistance_url).call() {
            Ok(mut response) => {
                let mut file = File::create(&download)?;
                let mut source = response.body_mut().as_reader();
                let mut size = 0;
                let mut complete = true;
                loop {
                    let mut chunk = Vec::with_capacity(8192);
                    match source.by_ref().take(8192).read_to_end(&mut chunk) {
                        Ok(0) => break,
                        Ok(count) => {
                            file.write_all(&chunk[..count])?;
                            size += count;
                        }
                        Err(error) => {
                            logger.emit(openpilot_logging::log_site!(), {
                                let mut record = Record::text(
                                    Level::Error,
                                    "Failed to download assistance file".into(),
                                );
                                record.exception = Some(error.to_string());
                                record
                            })?;
                            complete = false;
                            break;
                        }
                    }
                    if size > 100_000 {
                        logger.emit(
                            openpilot_logging::log_site!(),
                            Record::text(
                                Level::Error,
                                "Qcom assistance data larger than expected".into(),
                            ),
                        )?;
                        complete = false;
                        break;
                    }
                }
                if complete {
                    fs::rename(&download, &config.assistance)?;
                }
            }
            Err(error) => {
                logger.emit(openpilot_logging::log_site!(), {
                    let mut record =
                        Record::text(Level::Error, "Failed to download assistance file".into());
                    record.exception = Some(error.to_string());
                    record
                })?;
            }
        }
        match pause(Duration::from_secs(10), stop) {
            Ok(()) | Err(Error::Stopped) => (),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
trait AtSession {
    fn command(&self, command: &str, stop: &AtomicBool) -> Result<String, Error>;
    fn command_ok(&self, command: &str, stop: &AtomicBool) -> Result<String, Error>;
    fn upload(&self, name: &str, data: &[u8], stop: &AtomicBool) -> Result<(), Error>;
}

impl AtSession for crate::at::AtPort {
    fn command(&self, command: &str, stop: &AtomicBool) -> Result<String, Error> {
        Self::command(self, command, stop)
    }
    fn command_ok(&self, command: &str, stop: &AtomicBool) -> Result<String, Error> {
        Self::command_ok(self, command, stop)
    }
    fn upload(&self, name: &str, data: &[u8], stop: &AtomicBool) -> Result<(), Error> {
        Self::upload(self, name, data, stop)
    }
}

fn inject_with(
    at: &impl AtSession,
    data: &[u8],
    mut clock_valid: impl FnMut() -> Result<bool, Error>,
    retry_delay: Duration,
    stop: &AtomicBool,
) -> Result<bool, Error> {
    const NAME: &str = "xtra3grc.bin";
    for _ in 0..5 {
        let _ = at.command(&format!("AT+QFDEL=\"UFS:{NAME}\""), stop);
        let result = at.upload(NAME, data, stop).and_then(|()| {
            if clock_valid()? {
                at.command_ok(
                    &format!(
                        "AT+QGPSXTRATIME=0,\"{}\",1,1,5",
                        chrono::Utc::now().format("%Y/%m/%d,%H:%M:%S")
                    ),
                    stop,
                )?;
            }
            at.command_ok(&format!("AT+QGPSXTRADATA=\"UFS:{NAME}\""), stop)
        });
        let _ = at.command(&format!("AT+QFDEL=\"UFS:{NAME}\""), stop);
        match result {
            Ok(_) => return Ok(true),
            Err(Error::Stopped) => return Err(Error::Stopped),
            Err(error) => println!("inject_assistance failed ({error}), trying again"),
        }
        pause(retry_delay, stop)?;
    }
    Ok(false)
}

/// Load XTRA data over AT (Quectel GNSS app note: upload to UFS, set the
/// reference time, apply, delete). carrot/openpilot's `mmcli` injection fails
/// on every start since its own modem daemon masks ModemManager; the modem's
/// XTRA data then stays expired. Failures stay non-fatal like the source.
pub fn inject(config: &Config, stop: &AtomicBool) -> Result<(), Error> {
    let data = fs::read(&config.assistance)?;
    if inject_with(
        &config.at,
        &data,
        || {
            Ok(openpilot_timed::clock::valid(
                &openpilot_timed::clock::SystemClock,
                &config.systemd,
            )?)
        },
        Duration::from_millis(200),
        stop,
    )? {
        Factory::for_runtime()?.logger().emit(
            openpilot_logging::log_site!(),
            Record::text(Level::Info, "successfully loaded assistance data".into()),
        )?;
    } else {
        println!("inject_assistance failed after retry");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::at::AtPort;
    use std::{
        collections::VecDeque,
        os::unix::net::UnixStream,
        sync::Mutex,
        thread,
    };

    struct PipeResponder {
        time_replies: Mutex<VecDeque<String>>,
        data_replies: Mutex<VecDeque<String>>,
        uploads: Mutex<usize>,
        time_calls: Mutex<usize>,
        data_calls: Mutex<usize>,
        deletes: Mutex<usize>,
    }

    impl PipeResponder {
        fn new(time_replies: &[&str], data_replies: &[&str]) -> Self {
            Self {
                time_replies: Mutex::new(
                    time_replies.iter().map(|s| (*s).to_owned()).collect(),
                ),
                data_replies: Mutex::new(
                    data_replies.iter().map(|s| (*s).to_owned()).collect(),
                ),
                uploads: Mutex::new(0),
                time_calls: Mutex::new(0),
                data_calls: Mutex::new(0),
                deletes: Mutex::new(0),
            }
        }

        fn exchange_pipe(
            command: &str,
            response: String,
            stop: &AtomicBool,
        ) -> Result<crate::at::Reply, Error> {
            let (mut client, mut server) = UnixStream::pair()?;
            let expected = format!("{command}\r");
            let responder = thread::spawn(move || {
                let mut received = Vec::new();
                let mut byte = [0u8; 1];
                while server.read(&mut byte).unwrap() == 1 {
                    received.push(byte[0]);
                    if byte[0] == b'\r' {
                        break;
                    }
                }
                assert_eq!(String::from_utf8_lossy(&received), expected);
                server.write_all(response.as_bytes()).unwrap();
                server.flush().unwrap();
            });
            let reply = AtPort::exchange_io(&mut client, command, stop);
            responder.join().expect("AT responder thread panicked");
            reply
        }

        fn reply_for(&self, command: &str) -> String {
            if command.starts_with("AT+QFDEL=") {
                let mut deletes = self.deletes.lock().unwrap();
                *deletes += 1;
                if *deletes == 1 {
                    "+CME ERROR: 405\r\n".into()
                } else {
                    "OK\r\n".into()
                }
            } else if command.starts_with("AT+QGPSXTRATIME=") {
                *self.time_calls.lock().unwrap() += 1;
                self.time_replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| "OK\r\n".into())
            } else if command.starts_with("AT+QGPSXTRADATA=") {
                *self.data_calls.lock().unwrap() += 1;
                self.data_replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| "ERROR\r\n".into())
            } else {
                panic!("unexpected AT command: {command}");
            }
        }
    }

    impl AtSession for PipeResponder {
        fn command(&self, command: &str, stop: &AtomicBool) -> Result<String, Error> {
            let response = self.reply_for(command);
            Self::exchange_pipe(command, response, stop).map(|reply| reply.body)
        }

        fn command_ok(&self, command: &str, stop: &AtomicBool) -> Result<String, Error> {
            let response = self.reply_for(command);
            let reply = Self::exchange_pipe(command, response, stop)?;
            AtPort::require_ok(command, reply)
        }

        fn upload(&self, name: &str, data: &[u8], stop: &AtomicBool) -> Result<(), Error> {
            *self.uploads.lock().unwrap() += 1;
            let (mut client, mut server) = UnixStream::pair()?;
            let expected_cmd = format!("AT+QFUPL=\"UFS:{name}\",{},60\r", data.len());
            let expected_payload = data.to_vec();
            let responder = thread::spawn(move || {
                let mut cmd_buf = Vec::new();
                let mut byte = [0u8; 1];
                while server.read(&mut byte).unwrap() == 1 {
                    cmd_buf.push(byte[0]);
                    if byte[0] == b'\r' {
                        break;
                    }
                }
                assert_eq!(String::from_utf8_lossy(&cmd_buf), expected_cmd);
                server.write_all(b"\r\nCONNECT\r\n").unwrap();
                server.flush().unwrap();
                let mut payload = vec![0u8; expected_payload.len()];
                server.read_exact(&mut payload).unwrap();
                assert_eq!(payload, expected_payload);
                server
                    .write_all(
                        format!("\r\n+QFUPL: {},0\r\n\r\nOK\r\n", expected_payload.len())
                            .as_bytes(),
                    )
                    .unwrap();
                server.flush().unwrap();
            });
            let result = AtPort::upload_io(&mut client, name, data, stop);
            responder.join().expect("upload responder thread panicked");
            result
        }
    }

    #[test]
    fn inject_retries_on_error_and_cme_error_until_ok() -> Result<(), Error> {
        let stop = AtomicBool::new(false);
        let at = PipeResponder::new(
            &["OK\r\n", "OK\r\n", "OK\r\n"],
            &["ERROR\r\n", "+CME ERROR: 501\r\n", "OK\r\n"],
        );
        let loaded = inject_with(&at, b"xtra-payload", || Ok(true), Duration::ZERO, &stop)?;
        assert!(loaded);
        assert_eq!(*at.uploads.lock().unwrap(), 3);
        assert_eq!(*at.time_calls.lock().unwrap(), 3);
        assert_eq!(*at.data_calls.lock().unwrap(), 3);
        assert_eq!(*at.deletes.lock().unwrap(), 6);
        Ok(())
    }

    #[test]
    fn inject_retries_when_xtratime_fails_without_applying_xtradata() -> Result<(), Error> {
        let stop = AtomicBool::new(false);
        let at = PipeResponder::new(&["+CME ERROR: 505\r\n", "OK\r\n"], &["OK\r\n"]);
        let loaded = inject_with(&at, b"xtra-payload", || Ok(true), Duration::ZERO, &stop)?;
        assert!(loaded);
        assert_eq!(*at.uploads.lock().unwrap(), 2);
        assert_eq!(*at.time_calls.lock().unwrap(), 2);
        assert_eq!(*at.data_calls.lock().unwrap(), 1);
        Ok(())
    }

    #[test]
    fn inject_exhausts_five_attempts_on_persistent_error() -> Result<(), Error> {
        let stop = AtomicBool::new(false);
        let at = PipeResponder::new(&[], &["+CME ERROR: 501\r\n"; 5]);
        let loaded = inject_with(&at, b"xtra-payload", || Ok(false), Duration::ZERO, &stop)?;
        assert!(!loaded);
        assert_eq!(*at.uploads.lock().unwrap(), 5);
        assert_eq!(*at.data_calls.lock().unwrap(), 5);
        assert_eq!(*at.deletes.lock().unwrap(), 10);
        Ok(())
    }
}
