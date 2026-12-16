use crate::{numeric, Error};
use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::Read,
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub struct HardwarePaths {
    pub cmdline: PathBuf,
    pub model: PathBuf,
    pub version: PathBuf,
    pub modem: PathBuf,
    pub voltage: PathBuf,
    pub current: PathBuf,
    pub power: PathBuf,
    pub som_voltage: PathBuf,
    pub som_current: PathBuf,
    pub max_brightness: PathBuf,
    pub brightness: PathBuf,
    pub gpu_busy: PathBuf,
    pub route: PathBuf,
    pub thermal: PathBuf,
    pub nm_connections: [PathBuf; 2],
    pub encoder_state: PathBuf,
    pub wpa_control: PathBuf,
    pub wwan_stats: PathBuf,
}
impl HardwarePaths {
    /// An alternate filesystem root is explicit; defaults always use real paths.
    pub fn under(root: &Path) -> Self {
        let path = |name: &str| root.join(name.trim_start_matches('/'));
        Self {
            cmdline: path("/proc/cmdline"),
            model: path("/sys/firmware/devicetree/base/model"),
            version: path("/VERSION"),
            modem: path("/dev/shm/modem"),
            voltage: path("/sys/class/hwmon/hwmon1/in1_input"),
            current: path("/sys/class/hwmon/hwmon1/curr1_input"),
            power: path("/sys/class/hwmon/hwmon1/power1_input"),
            som_voltage: path("/sys/class/power_supply/bms/voltage_now"),
            som_current: path("/sys/class/power_supply/bms/current_now"),
            max_brightness: path("/sys/class/backlight/panel0-backlight/max_brightness"),
            brightness: path("/sys/class/backlight/panel0-backlight/brightness"),
            gpu_busy: path("/sys/class/kgsl/kgsl-3d0/gpubusy"),
            route: path("/proc/net/route"),
            thermal: path("/sys/devices/virtual/thermal"),
            nm_connections: [
                path("/run/NetworkManager/system-connections"),
                path("/data/etc/NetworkManager/system-connections"),
            ],
            encoder_state: path("/sys/kernel/debug/msm_vidc/core0/info"),
            wpa_control: path("/run/wpa_supplicant/wlan0"),
            wwan_stats: path("/sys/class/net/wwan0/statistics"),
        }
    }
}
impl Default for HardwarePaths {
    fn default() -> Self {
        Self::under(Path::new("/"))
    }
}

pub trait Commands {
    fn output(&self, program: &OsStr, args: &[OsString]) -> Result<String, Error>;
    fn output_quiet_timeout(
        &self,
        program: &OsStr,
        args: &[OsString],
        _timeout: Duration,
    ) -> Result<String, Error> {
        self.output(program, args)
    }
}
#[derive(Default)]
pub struct NativeCommands;
impl Commands for NativeCommands {
    fn output(&self, program: &OsStr, args: &[OsString]) -> Result<String, Error> {
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit())
            .output()?;
        if !output.status.success() {
            return Err(Error::Command(output.status));
        }
        decode_text(output.stdout)
    }
    fn output_quiet_timeout(
        &self,
        program: &OsStr,
        args: &[OsString],
        timeout: Duration,
    ) -> Result<String, Error> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("child stdout pipe unavailable"))?;
        let reader = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut buf = Vec::new();
            stdout.read_to_end(&mut buf)?;
            Ok(buf)
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Timeout);
            }
            let remaining = deadline.saturating_duration_since(now);
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        };
        let bytes = reader
            .join()
            .map_err(|_| std::io::Error::other("stdout reader thread panicked"))??;
        if !status.success() {
            return Err(Error::Command(status));
        }
        decode_text(bytes)
    }
}
pub(crate) fn sudo_read(commands: &impl Commands, path: &Path) -> String {
    let mut command = OsString::from("sudo cat ");
    command.push(path);
    match commands.output(OsStr::new("/bin/sh"), &[OsString::from("-c"), command]) {
        Ok(value) => numeric::trim(&value).to_owned(),
        Err(_) => String::new(), // common.utils.sudo_read catches every command/decode error.
    }
}
pub(crate) fn read_text(path: &Path) -> Result<String, Error> {
    decode_text(std::fs::read(path)?)
}
fn decode_text(bytes: Vec<u8>) -> Result<String, Error> {
    Ok(String::from_utf8(bytes)?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}
pub(crate) fn read_integer(path: &Path) -> Result<BigInt, Error> {
    numeric::integer(&read_text(path)?, 10)
}
pub(crate) fn read_integer_default(path: &Path) -> BigInt {
    match read_integer(path) {
        Ok(value) => value,
        Err(_) => BigInt::zero(),
    }
}

pub fn get_cmdline(path: &Path) -> Result<BTreeMap<String, String>, Error> {
    let mut fields = BTreeMap::new();
    for item in read_text(path)?.split(' ') {
        let mut pair = item.split('=');
        if let (Some(key), Some(value), None) = (pair.next(), pair.next(), pair.next()) {
            fields.insert(key.into(), value.into());
        }
    }
    Ok(fields)
}
pub fn get_default_route_iface(path: &Path) -> Result<Option<String>, Error> {
    let mut routes = Vec::new();
    for line in read_text(path)?.split_terminator('\n').skip(1) {
        let fields: Vec<_> = line
            .split(numeric::whitespace)
            .filter(|s| !s.is_empty())
            .collect();
        if *fields.get(1).ok_or(Error::Index)? != "00000000" {
            continue;
        }
        if (numeric::integer(fields.get(3).ok_or(Error::Index)?, 16)? & BigInt::from(1)).is_zero() {
            continue;
        }
        routes.push((
            numeric::integer(fields.get(6).ok_or(Error::Index)?, 10)?,
            fields[0].to_owned(),
        ));
    }
    Ok(routes.into_iter().min().map(|(_, interface)| interface))
}
pub(crate) fn monotonic() -> Result<f64, Error> {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Ok(time.tv_sec.to_f64().ok_or(Error::Overflow)?
        + time.tv_nsec.to_f64().ok_or(Error::Overflow)? / 1e9)
}
fn bind_wpa() -> Result<UnixDatagram, Error> {
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::net::SocketAddrExt;
        let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let nanos = u128::try_from(time.tv_sec).map_err(|_| Error::Overflow)? * 1_000_000_000
            + u128::try_from(time.tv_nsec).map_err(|_| Error::Overflow)?;
        let name = format!("openpilot-wpa-{}-{nanos}", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
        Ok(UnixDatagram::bind_addr(&address)?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "Tici WPA requires Linux abstract Unix sockets",
        )
        .into())
    }
}
fn socket_call<T>(
    socket: &UnixDatagram,
    timeout: Duration,
    read: bool,
    mut call: impl FnMut() -> std::io::Result<T>,
) -> Result<T, Error> {
    let start = Instant::now();
    loop {
        if !timeout.is_zero() {
            let remaining = timeout
                .checked_sub(start.elapsed())
                .filter(|value| !value.is_zero())
                .ok_or(Error::Timeout)?;
            if read {
                socket.set_read_timeout(Some(remaining))?;
            } else {
                socket.set_write_timeout(Some(remaining))?;
            }
        }
        match call() {
            Ok(value) => return Ok(value),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error)
                if !timeout.is_zero()
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
            {
                return Err(Error::Timeout)
            }
            Err(error) => return Err(error.into()),
        }
    }
}
fn splitlines(text: &str) -> impl Iterator<Item = &str> {
    text.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}
pub fn wpa_supplicant_cmd(
    endpoint: &Path,
    command: &str,
    timeout: Duration,
) -> Result<BTreeMap<String, String>, Error> {
    let socket = bind_wpa()?;
    socket.set_nonblocking(timeout.is_zero())?;
    socket.connect(endpoint)?;
    socket_call(&socket, timeout, false, || socket.send(command.as_bytes()))?;
    let mut bytes = [0_u8; 8192];
    loop {
        let size = socket_call(&socket, timeout, true, || socket.recv(&mut bytes))?;
        let output = String::from_utf8_lossy(&bytes[..size]);
        if output.starts_with('<') {
            continue;
        }
        if output.starts_with("FAIL") {
            return Ok(BTreeMap::new());
        }
        return Ok(splitlines(&output)
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(key, value)| (key.into(), value.into()))
            })
            .collect());
    }
}

#[cfg(test)]
mod tests {
    use super::{Commands, HardwarePaths, NativeCommands};
    use crate::Error;
    use std::{
        ffi::{OsStr, OsString},
        path::Path,
        time::{Duration, Instant},
    };

    #[test]
    fn hardware_paths_populate_wwan_stats() {
        assert_eq!(
            HardwarePaths::default().wwan_stats,
            Path::new("/sys/class/net/wwan0/statistics")
        );
        assert_eq!(
            HardwarePaths::under(Path::new("/tmp/fixture")).wwan_stats,
            Path::new("/tmp/fixture/sys/class/net/wwan0/statistics")
        );
    }

    #[test]
    fn output_quiet_timeout_reads_small_and_large_stdout_without_deadlock() {
        let commands = NativeCommands;
        let out = commands
            .output_quiet_timeout(
                OsStr::new("/bin/sh"),
                &[
                    OsString::from("-c"),
                    OsString::from("printf 'hello\\n'; printf 'err\\n' >&2"),
                ],
                Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(out, "hello\n");

        // Emit 131,072 bytes (> 64 KiB pipe buffer) to verify concurrent stdout draining.
        let large = commands
            .output_quiet_timeout(
                OsStr::new("/bin/sh"),
                &[
                    OsString::from("-c"),
                    OsString::from(
                        "a='aaaaaaaa'; i=0; while [ $i -lt 14 ]; do a=\"$a$a\"; i=$((i+1)); done; printf '%s' \"$a\"",
                    ),
                ],
                Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(large.len(), 131_072);
        assert!(large.bytes().all(|b| b == b'a'));
    }

    #[test]
    fn output_quiet_timeout_propagates_nonzero_exit_status() {
        let commands = NativeCommands;
        let err = commands
            .output_quiet_timeout(
                OsStr::new("/bin/sh"),
                &[OsString::from("-c"), OsString::from("exit 7")],
                Duration::from_secs(2),
            )
            .unwrap_err();
        match err {
            Error::Command(status) => assert_eq!(status.code(), Some(7)),
            other => panic!("expected Error::Command, got {other:?}"),
        }
    }

    #[test]
    fn output_quiet_timeout_kills_and_reaps_timed_out_child() {
        let commands = NativeCommands;
        let start = Instant::now();
        let err = commands
            .output_quiet_timeout(
                OsStr::new("/bin/sh"),
                &[OsString::from("-c"), OsString::from("exec sleep 5")],
                Duration::from_millis(60),
            )
            .unwrap_err();
        assert!(matches!(err, Error::Timeout), "expected Error::Timeout, got {err:?}");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "timed out command took too long: {:?}",
            start.elapsed()
        );
    }
}
