use crate::{runtime::pause, Error};
use rustix::fs::{flock, FlockOperation};
use serialport::SerialPort;
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub body: String,
    pub status: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct AtPort {
    pub path: PathBuf,
    pub lock: PathBuf,
}
fn unsupported_line_control(error: &serialport::Error) -> bool {
    // serialport's pinned nix adapter retains errno descriptions but not errno numbers.
    matches!(
        error.description.as_str(),
        "Invalid argument" | "Not a typewriter"
    )
}
impl AtPort {
    /// Hold the modem lock and open the port with DTR/RTS raised.
    fn open(&self, stop: &AtomicBool) -> Result<(std::fs::File, serialport::TTYPort), Error> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o666)
            .open(&self.lock)?;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Stopped);
            }
            match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => break,
                Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => {
                    pause(Duration::from_millis(20), stop)?
                }
                Err(error) => return Err(error.into()),
            }
        }
        let mut port = serialport::new(self.path.to_string_lossy(), 115200)
            .exclusive(false)
            .timeout(Duration::from_millis(50))
            .preserve_dtr_on_open()
            .open_native()?;
        match port
            .write_data_terminal_ready(true)
            .and_then(|()| port.write_request_to_send(true))
        {
            Ok(()) => (),
            Err(error) if unsupported_line_control(&error) => (),
            Err(error) => return Err(error.into()),
        }
        port.clear(serialport::ClearBuffer::Input)?;
        Ok((lock, port))
    }

    pub(crate) fn exchange_io(
        port: &mut (impl Read + Write),
        command: &str,
        stop: &AtomicBool,
    ) -> Result<Reply, Error> {
        port.write_all(format!("{command}\r").as_bytes())?;
        let mut lines = Vec::new();
        loop {
            let mut raw = Vec::new();
            let mut deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if stop.load(Ordering::Relaxed) {
                    return Err(Error::Stopped);
                }
                let mut byte = [0];
                match port.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {
                        raw.push(byte[0]);
                        if byte[0] == b'\n' {
                            break;
                        }
                        deadline = Instant::now() + Duration::from_secs(5);
                    }
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                        if Instant::now() >= deadline {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                    Err(error) => return Err(error.into()),
                }
            }
            if raw.is_empty() {
                return Err(Error::AtTimeout(command.into()));
            }
            let text = String::from_utf8_lossy(&raw);
            let line =
                text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'));
            if matches!(line, "OK" | "ERROR") || line.starts_with("+CME ERROR") {
                return Ok(Reply {
                    body: lines.join("\n"),
                    status: line.to_owned(),
                });
            }
            if !line.is_empty() && line != command {
                lines.push(line.to_owned());
            }
        }
    }

    pub(crate) fn require_ok(command: &str, reply: Reply) -> Result<String, Error> {
        if reply.status == "OK" {
            Ok(reply.body)
        } else {
            Err(Error::Response(format!(
                "AT command {command} failed: {}",
                reply.status
            )))
        }
    }

    fn exchange(&self, command: &str, stop: &AtomicBool) -> Result<Reply, Error> {
        let (_lock, mut port) = self.open(stop)?;
        Self::exchange_io(&mut port, command, stop)
    }

    /// Read until a line starting with one of `ends`, EOF, or the deadline.
    fn read_until(
        port: &mut impl Read,
        ends: &[&str],
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<String, Error> {
        let deadline = Instant::now() + timeout;
        let mut text = String::new();
        let mut buffer = [0; 256];
        while Instant::now() < deadline {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Stopped);
            }
            match port.read(&mut buffer) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "serial AT port closed",
                    )
                    .into());
                }
                Ok(n) => text.push_str(&String::from_utf8_lossy(&buffer[..n])),
                Err(error)
                    if matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
                Err(error) => return Err(error.into()),
            }
            if text
                .lines()
                .any(|line| ends.iter().any(|end| line.trim().starts_with(end)))
            {
                return Ok(text);
            }
        }
        Err(Error::AtTimeout(ends.join("|")))
    }

    pub(crate) fn upload_io(
        port: &mut (impl Read + Write),
        name: &str,
        data: &[u8],
        stop: &AtomicBool,
    ) -> Result<(), Error> {
        port.write_all(format!("AT+QFUPL=\"UFS:{name}\",{},60\r", data.len()).as_bytes())?;
        let reply = Self::read_until(
            port,
            &["CONNECT", "ERROR", "+CME ERROR"],
            Duration::from_secs(5),
            stop,
        )?;
        if !reply.contains("CONNECT") {
            return Err(Error::Protocol("modem refused the XTRA upload"));
        }
        for chunk in data.chunks(1024) {
            port.write_all(chunk)?;
        }
        port.flush()?;
        let reply = Self::read_until(
            port,
            &["OK", "ERROR", "+CME ERROR"],
            Duration::from_secs(20),
            stop,
        )?;
        if !reply.contains(&format!("+QFUPL: {},", data.len()))
            || !reply.lines().any(|l| l.trim() == "OK")
        {
            return Err(Error::Protocol("XTRA upload incomplete"));
        }
        Ok(())
    }

    /// `AT+QFUPL` a file to the modem's UFS. ModemManager is masked by the
    /// modem daemon, so `mmcli --location-inject-assistance-data` cannot work.
    pub fn upload(&self, name: &str, data: &[u8], stop: &AtomicBool) -> Result<(), Error> {
        let (_lock, mut port) = self.open(stop)?;
        Self::upload_io(&mut port, name, data, stop)
    }

    fn command_reply(&self, command: &str, stop: &AtomicBool) -> Result<Reply, Error> {
        for attempt in 0..5 {
            match self.exchange(command, stop) {
                Ok(value) => return Ok(value),
                Err(Error::Stopped) => return Err(Error::Stopped),
                Err(error) => {
                    println!("at_cmd failed, trying again");
                    pause(Duration::from_secs(1), stop)?;
                    if attempt == 4 {
                        return Err(error);
                    }
                }
            }
        }
        Err(Error::Protocol("AT retry loop exhausted"))
    }

    pub fn command(&self, command: &str, stop: &AtomicBool) -> Result<String, Error> {
        self.command_reply(command, stop).map(|reply| reply.body)
    }

    pub fn command_ok(&self, command: &str, stop: &AtomicBool) -> Result<String, Error> {
        let reply = self.command_reply(command, stop)?;
        Self::require_ok(command, reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::net::UnixStream, thread};

    #[test]
    fn read_until_returns_eof_immediately_without_spinning() -> Result<(), Error> {
        let stop = AtomicBool::new(false);

        let (mut reader, writer) = UnixStream::pair()?;
        drop(writer);
        let started = Instant::now();
        let err = AtPort::read_until(
            &mut reader,
            &["CONNECT", "ERROR", "+CME ERROR"],
            Duration::from_secs(5),
            &stop,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "EOF took {:?}",
            started.elapsed()
        );

        let (mut reader, mut writer) = UnixStream::pair()?;
        writer.write_all(b"PARTIAL\r\n")?;
        drop(writer);
        let started = Instant::now();
        let err = AtPort::read_until(
            &mut reader,
            &["OK", "ERROR", "+CME ERROR"],
            Duration::from_secs(5),
            &stop,
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof after partial line, got {err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(1));

        let (mut reader, mut writer) = UnixStream::pair()?;
        writer.write_all(b"\r\nCONNECT\r\n")?;
        drop(writer);
        let reply = AtPort::read_until(
            &mut reader,
            &["CONNECT", "ERROR", "+CME ERROR"],
            Duration::from_secs(5),
            &stop,
        )?;
        assert!(reply.contains("CONNECT"));
        Ok(())
    }

    #[test]
    fn exchange_and_require_ok_check_terminal_status() -> Result<(), Error> {
        let stop = AtomicBool::new(false);
        for (command, wire, expected_body, expected_status, ok) in [
            ("AT+QGPS?", "+QGPS: 1\r\nOK\r\n", "+QGPS: 1", "OK", true),
            (
                "AT+QGPSXTRADATA=\"UFS:xtra3grc.bin\"",
                "ERROR\r\n",
                "",
                "ERROR",
                false,
            ),
            (
                "AT+QGPSXTRADATA=\"UFS:xtra3grc.bin\"",
                "+CME ERROR: 501\r\n",
                "",
                "+CME ERROR: 501",
                false,
            ),
        ] {
            let (mut client, mut server) = UnixStream::pair()?;
            let expected_tx = format!("{command}\r");
            let wire_bytes = wire.as_bytes().to_vec();
            let responder = thread::spawn(move || {
                let mut rx = Vec::new();
                let mut byte = [0u8; 1];
                while server.read(&mut byte).unwrap() == 1 {
                    rx.push(byte[0]);
                    if byte[0] == b'\r' {
                        break;
                    }
                }
                assert_eq!(String::from_utf8_lossy(&rx), expected_tx);
                server.write_all(&wire_bytes).unwrap();
                server.flush().unwrap();
            });
            let reply = AtPort::exchange_io(&mut client, command, &stop)?;
            responder.join().expect("responder thread panicked");
            assert_eq!(reply.body, expected_body);
            assert_eq!(reply.status, expected_status);
            let checked = AtPort::require_ok(command, reply);
            if ok {
                assert_eq!(checked?, expected_body);
            } else {
                assert!(matches!(checked, Err(Error::Response(_))));
            }
        }
        Ok(())
    }
}
