//! Bounded, standalone Panda inspection. Never launch a manager, firmware
//! supervisor, recovery, CAN sender or OBD client. Do not share a live Panda.
use openpilot_cereal::car_capnp::car_params::SafetyModel;
use openpilot_pandad::{
    can::{Decoder, RECEIVE_SIZE},
    can_io::BulkTransport,
    device::{Control, Transport},
    health::Health,
    native_transport::{Factory, Handle},
};
use std::{
    error::Error,
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

// The inspection loop only has read capabilities. In particular, do not
// use Device::connect/configure or CanIo::receive (writes on bad checksum).
trait Reader {
    fn status(&self, request: u8, out: &mut [u8]) -> Result<()>;
    fn frames(&self, out: &mut [u8]) -> Result<usize>;
}

impl Reader for Handle {
    fn status(&self, request: u8, out: &mut [u8]) -> Result<()> {
        if !matches!(request, 0xd2..=0xd4)
            || usize::try_from(self.control_read(Control::new(request, 0, 0), out)?)? != out.len()
        {
            return Err("invalid Panda read".into());
        }
        Ok(())
    }

    fn frames(&self, out: &mut [u8]) -> Result<usize> {
        let n = usize::try_from(self.bulk_read(0x81, out, 100)?)?;
        if !self.connected() || !self.comms_healthy() || n > out.len() {
            return Err("Panda connection lost".into());
        }
        Ok(n)
    }
}

fn check(reader: &impl Reader) -> Result<Health> {
    let mut raw = [0; Health::PACKET_SIZE];
    reader.status(0xd2, &mut raw)?;
    let h = Health::from_packet(&raw);
    let model = u16::from(h.safety_model);
    let read_only_model =
        model == u16::from(SafetyModel::NoOutput) || model == u16::from(SafetyModel::Silent);
    if h.controls_allowed != 0
        || h.faults != 0
        || h.fault_status != 0
        || h.safety_rx_checks_invalid != 0
        || h.safety_param != 0
        || !read_only_model
    {
        return Err(format!(
            "Panda is not in healthy noOutput/silent mode (safety_model={}, safety_param={}, controls_allowed={}, faults={}, fault_status={}, safety_rx_checks_invalid={})",
            h.safety_model,
            h.safety_param,
            h.controls_allowed,
            h.faults,
            h.fault_status,
            h.safety_rx_checks_invalid
        )
        .into());
    }
    Ok(h)
}

fn continuity(first: &Health, current: &Health) -> Result<()> {
    if current.uptime < first.uptime
        || current.harness_status != first.harness_status
        || current.rx_overflow != first.rx_overflow
        || current.tx_overflow != first.tx_overflow
        || current.spi_checksum_errors != first.spi_checksum_errors
        || current.safety_rx_invalid != first.safety_rx_invalid
        || current.safety_tx_blocked != first.safety_tx_blocked
    {
        return Err("board status changed or traffic was lost during observation".into());
    }
    Ok(())
}

fn verify(reader: &impl Reader, signed: &[u8]) -> Result<()> {
    let mut signature = [0; 128];
    reader.status(0xd3, &mut signature[..64])?;
    reader.status(0xd4, &mut signature[64..])?;
    if signed.len() <= signature.len() || signature == [0; 128] || !signed.ends_with(&signature) {
        return Err("Panda firmware mismatch, stopped without flashing".into());
    }
    check(reader).map(|_| ())
}

const DRAIN_MAX_READS: usize = 32;
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

fn drain_stale_rx(reader: &impl Reader) -> Result<(u64, u64)> {
    // Panda's can_rx_q ring buffer retains older frames (including pre-SILENT
    // forwarded/TX echo frames with src=128..131) on overflow until a reader
    // pops 0x81. Once check() has already verified NoOutput/Silent mode, drain
    // the bounded pre-silent backlog read-only before starting the 30s window.
    let mut decoder = Decoder::new(0);
    let mut bytes = [0; RECEIVE_SIZE];
    let mut drained_frames = 0_u64;
    let mut drained_echoes = 0_u64;
    let start = Instant::now();
    for _ in 0..DRAIN_MAX_READS {
        let n = reader.frames(&mut bytes)?;
        let mut frames = vec![];
        let data = bytes.get(..n).ok_or("invalid transfer size")?;
        if !decoder.push(data, &mut frames)? {
            return Err("invalid CAN checksum".into());
        }
        let mut echoes_in_chunk = 0_u64;
        for frame in frames {
            drained_frames += 1;
            if matches!(frame.src, 0..=3) {
                continue;
            }
            if matches!(frame.src, 128..=131) {
                echoes_in_chunk += 1;
                drained_echoes += 1;
            } else {
                return Err(format!(
                    "unexpected bus during pre-observation drain (src={}, addr={:#x})",
                    frame.src, frame.address
                )
                .into());
            }
        }
        if decoder.remaining().is_empty()
            && (n == 0 || (n < RECEIVE_SIZE && echoes_in_chunk == 0))
        {
            return Ok((drained_frames, drained_echoes));
        }
        if start.elapsed() >= DRAIN_TIMEOUT {
            break;
        }
    }
    Err("persistent transmitted CAN echo or backlog during pre-observation drain".into())
}

fn sample(reader: &impl Reader, decoder: &mut Decoder, counts: &mut [u64; 4]) -> Result<()> {
    let mut bytes = [0; RECEIVE_SIZE];
    let n = reader.frames(&mut bytes)?;
    let mut frames = vec![];
    let data = bytes.get(..n).ok_or("invalid transfer size")?;
    if !decoder.push(data, &mut frames)? {
        return Err("invalid CAN checksum".into());
    }
    for frame in frames {
        let count = counts.get_mut(usize::try_from(frame.src)?).ok_or_else(|| {
            format!(
                "unexpected bus or transmitted CAN echo (src={}, addr={:#x})",
                frame.src, frame.address
            )
        })?;
        *count += 1;
    }
    Ok(())
}

// A second reader can consume frames intended for the running daemon.
// Linux truncates comm to 15 bytes, and Python daemons show up as `python3` or
// `openpilot.selfd` in comm, so inspect both comm and NUL-delimited cmdline.
// Check again during the observation.
fn competing(name: &str) -> bool {
    [
        "manager",
        "manager.py",
        "openpilot-manager",
        "pandad",
        "_pandad",
        "pandad.py",
        "openpilot-pandad",
        "openpilot-pandad-supervisor",
        "obdd",
        "openpilot-obdd",
        "ssikssik-obdd",
        "card",
        "openpilot-card",
        "ssikssik_observe",
    ]
    .iter()
    .any(|s| name == *s || name == &s[..s.len().min(15)])
}

fn competing_cmdline_target(token: &str) -> bool {
    matches!(
        token,
        "manager.py"
            | "pandad.py"
            | "card.py"
            | "obdd.py"
            | "openpilot.system.manager.manager"
            | "openpilot.selfdrive.pandad.pandad"
            | "openpilot.selfdrive.car.card"
            | "openpilot.selfdrive.ssikssik.obd.obdd"
            | "openpilot-manager"
            | "openpilot-pandad"
            | "openpilot-pandad-supervisor"
            | "openpilot-card"
            | "openpilot-obdd"
            | "ssikssik-obdd"
    )
}

fn competing_cmdline(cmdline: &[u8]) -> bool {
    let mut args = cmdline
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(String::from_utf8_lossy);
    let Some(first) = args.next() else {
        return false;
    };
    let first_base = first.rsplit('/').next().unwrap_or(first.as_ref());
    if competing(first_base) || competing_cmdline_target(first_base) {
        return true;
    }
    args.any(|arg| {
        let base = arg.rsplit('/').next().unwrap_or(arg.as_ref());
        competing_cmdline_target(base)
    })
}

fn competing_process(comm: &str, cmdline: &[u8]) -> bool {
    competing(comm.trim_end()) || competing_cmdline(cmdline)
}

fn read_proc_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ESRCH) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

fn require_idle_in(proc_root: &Path, self_pid: u32) -> Result<()> {
    for entry in fs::read_dir(proc_root)? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let proc_dir = entry.path();
        let Some(comm_bytes) = read_proc_file(&proc_dir.join("comm"))? else {
            continue;
        };
        let comm = String::from_utf8_lossy(&comm_bytes);
        let cmdline = read_proc_file(&proc_dir.join("cmdline"))?.unwrap_or_default();
        if competing_process(&comm, &cmdline) {
            return Err("another board user is running".into());
        }
    }
    Ok(())
}

fn require_idle() -> Result<()> {
    require_idle_in(Path::new("/proc"), std::process::id())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [flag, firmware] = args.as_slice() else {
        return Err("expected --observe-only PATH_TO_TRUSTED_SIGNED_FIRMWARE".into());
    };
    if flag != "--observe-only" || !Path::new("/TICI").is_file() {
        return Err("requires standalone device inspection".into());
    }
    require_idle()?;
    let signed = fs::read(firmware)?;
    let factory = Factory::system(Arc::new(|_, _| {}), Arc::new(|_| {}))?;
    let devices = factory.list(false)?;
    let [serial] = devices.as_slice() else {
        return Err("expected exactly one Panda".into());
    };
    let reader = factory.connect(serial)?;
    verify(&reader, &signed)?;
    let initial_health = check(&reader)?;
    if !matches!(initial_health.harness_status, 1 | 2) {
        return Err("no connected vehicle harness".into());
    }
    let (drained_frames, drained_echoes) = drain_stale_rx(&reader)?;
    if drained_frames > 0 {
        eprintln!(
            "pre-window drain: {drained_frames} buffered frames ({drained_echoes} pre-silent echoes)"
        );
    }
    require_idle()?;
    let mut previous_health = check(&reader)?;
    if !matches!(previous_health.harness_status, 1 | 2) {
        return Err("no connected vehicle harness".into());
    }
    let mut decoder = Decoder::new(0);
    let mut counts = [0; 4];
    let start = Instant::now();
    let mut previous = start;
    while start.elapsed() < Duration::from_secs(30) {
        sample(&reader, &mut decoder, &mut counts)?;
        if previous.elapsed() >= Duration::from_millis(100) {
            require_idle()?;
            let health = check(&reader)?;
            continuity(&previous_health, &health)?;
            previous_health = health;
            previous = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    require_idle()?;
    continuity(&previous_health, &check(&reader)?)?;
    if !decoder.remaining().is_empty() {
        return Err("incomplete final CAN packet".into());
    }
    println!(
        "noOutput/silent (model={}), received per bus: {counts:?}",
        previous_health.safety_model
    );
    if counts == [0; 4] {
        return Err("no CAN traffic observed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_board_users_including_truncated_comm() {
        for name in [
            "openpilot-panda",
            "openpilot-manag",
            "ssikssik_observ",
            "card",
            "_pandad",
        ] {
            assert!(competing(name));
        }
        assert!(!competing("systemd"));
    }

    #[test]
    fn reject_python_and_setproctitle_board_users_by_cmdline() {
        for (comm, cmdline) in [
            (
                "python3\n",
                &b"python3\0/data/openpilot/system/manager/manager.py\0"[..],
            ),
            (
                "python3\n",
                &b"/usr/bin/python3\0openpilot/selfdrive/pandad/pandad.py\0"[..],
            ),
            (
                "python3\n",
                &b"python3\0-m\0openpilot.selfdrive.pandad.pandad\0"[..],
            ),
            (
                "openpilot.selfd\n",
                &b"openpilot.selfdrive.pandad.pandad\0"[..],
            ),
            (
                "openpilot.selfd\n",
                &b"openpilot.selfdrive.car.card\0"[..],
            ),
            (
                "openpilot.selfd\n",
                &b"openpilot.selfdrive.ssikssik.obd.obdd\0"[..],
            ),
        ] {
            assert!(
                competing_process(comm, cmdline),
                "expected competing process for comm={comm:?} cmdline={:?}",
                String::from_utf8_lossy(cmdline)
            );
        }

        for (comm, cmdline) in [
            ("systemd\n", &b"/sbin/init\0"[..]),
            ("python3\n", &b"python3\0-m\0http.server\0"[..]),
            (
                "openpilot.selfd\n",
                &b"openpilot.selfdrive.locationd.locationd\0"[..],
            ),
            ("ls\n", &b"ls\0openpilot/selfdrive/pandad\0"[..]),
            (
                "timeout\n",
                &b"timeout\045\0/tmp/ssikssik_observe\0--observe-only\0fw\0"[..],
            ),
        ] {
            assert!(
                !competing_process(comm, cmdline),
                "expected unrelated process to be allowed for comm={comm:?} cmdline={:?}",
                String::from_utf8_lossy(cmdline)
            );
        }
    }

    struct TempProc(std::path::PathBuf);
    impl TempProc {
        fn new(name: &str) -> Result<Self> {
            let path =
                std::env::temp_dir().join(format!("ssikssik_observe_{}_{name}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }

        fn write_proc(&self, pid: u32, comm: &str, cmdline: &[u8]) -> Result<()> {
            let dir = self.0.join(pid.to_string());
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("comm"), comm)?;
            fs::write(dir.join("cmdline"), cmdline)?;
            Ok(())
        }
    }
    impl Drop for TempProc {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn require_idle_in_rejects_python_daemons_and_skips_self() -> Result<()> {
        let proc_root = TempProc::new("require_idle")?;
        fs::create_dir_all(proc_root.0.join("self"))?;
        proc_root.write_proc(
            100,
            "ssikssik_observ\n",
            b"/usr/local/bin/ssikssik_observe\0--observe-only\0fw\0",
        )?;
        proc_root.write_proc(101, "systemd\n", b"/sbin/init\0")?;
        proc_root.write_proc(
            102,
            "openpilot.selfd\n",
            b"openpilot.selfdrive.locationd.locationd\0",
        )?;
        require_idle_in(&proc_root.0, 100)?;

        for (comm, cmdline) in [
            (
                "python3\n",
                &b"python3\0/data/openpilot/system/manager/manager.py\0"[..],
            ),
            (
                "python3\n",
                &b"python3\0openpilot/selfdrive/pandad/pandad.py\0"[..],
            ),
            (
                "openpilot.selfd\n",
                &b"openpilot.selfdrive.pandad.pandad\0"[..],
            ),
            ("openpilot.selfd\n", &b"openpilot.selfdrive.car.card\0"[..]),
            (
                "openpilot.selfd\n",
                &b"openpilot.selfdrive.ssikssik.obd.obdd\0"[..],
            ),
        ] {
            proc_root.write_proc(103, comm, cmdline)?;
            assert!(
                require_idle_in(&proc_root.0, 100).is_err(),
                "expected require_idle_in to reject comm={comm:?} cmdline={:?}",
                String::from_utf8_lossy(cmdline)
            );
        }
        Ok(())
    }

    struct Fake(u8, u8, [u8; 6]);
    impl Reader for Fake {
        fn status(&self, request: u8, out: &mut [u8]) -> Result<()> {
            match request {
                0xd2 => {
                    out[35] = self.0;
                    out[37] = self.1;
                }
                0xd3 | 0xd4 => out.fill(7),
                _ => panic!("unexpected request"),
            }
            Ok(())
        }
        fn frames(&self, out: &mut [u8]) -> Result<usize> {
            out[..6].copy_from_slice(&self.2);
            Ok(6)
        }
    }

    #[test]
    fn requires_matching_firmware_and_persistent_no_output() {
        let mut device = Fake(0, u16::from(SafetyModel::NoOutput) as u8, [0; 6]);
        assert!(verify(&device, &[7; 129]).is_ok());
        assert!(verify(&device, &[8; 129]).is_err());
        assert!(verify(&device, &[7; 128]).is_err());
        // Parked Panda transitions NoOutput -> Silent after 2s without 0xf3 heartbeat.
        device.1 = u16::from(SafetyModel::Silent) as u8;
        assert!(check(&device).is_ok());
        device.0 = 1;
        assert!(check(&device).is_err());
        device.0 = 0;
        device.1 = u16::from(SafetyModel::HyundaiCanfd) as u8;
        assert!(check(&device).is_err());
    }

    #[test]
    fn stop_on_restart_disconnect_or_a_new_transport_error() {
        let start = Health {
            uptime: 12,
            harness_status: 2,
            rx_overflow: 7,
            ..Health::default()
        };
        assert!(continuity(&start, &start).is_ok());
        for bad in [
            Health { uptime: 1, ..start },
            Health {
                harness_status: 0,
                ..start
            },
            Health {
                rx_overflow: 8,
                ..start
            },
            Health {
                spi_checksum_errors: 1,
                ..start
            },
            Health {
                safety_rx_invalid: 1,
                ..start
            },
            Health {
                safety_tx_blocked: 1,
                ..start
            },
        ] {
            assert!(continuity(&start, &bad).is_err());
        }
    }

    #[test]
    fn no_checksum_recovery_or_tx_echo() {
        let mut decoder = Decoder::new(0);
        let mut counts = [0; 4];
        for row in [[0, 0, 0, 0, 0, 1], [0, 2, 0, 0, 0, 2]] {
            assert!(sample(&Fake(0, 0, row), &mut decoder, &mut counts).is_err());
        }
        sample(&Fake(0, 0, [0; 6]), &mut decoder, &mut counts).unwrap();
        assert_eq!(counts, [1, 0, 0, 0]);
    }

    #[test]
    fn drains_pre_silent_fifo_echoes_and_rejects_persistent_echoes() {
        use std::cell::Cell;
        struct Seq(Vec<Vec<u8>>, Cell<usize>);
        impl Reader for Seq {
            fn status(&self, _request: u8, _out: &mut [u8]) -> Result<()> {
                Ok(())
            }
            fn frames(&self, out: &mut [u8]) -> Result<usize> {
                let i = self.1.get();
                self.1.set(i + 1);
                let chunk = self.0.get(i).map(Vec::as_slice).unwrap_or(&[]);
                out[..chunk.len()].copy_from_slice(chunk);
                Ok(chunk.len())
            }
        }
        // First read has a stale pre-silent echo (src=128); second read has clean bus-0 RX.
        let seq = Seq(
            vec![vec![0, 2, 0, 0, 0, 2], vec![0, 0, 0, 0, 0, 0]],
            Cell::new(0),
        );
        assert_eq!(drain_stale_rx(&seq).unwrap(), (2, 1));
        assert_eq!(seq.1.get(), 2);

        // Persistent echoes that never clear fail closed.
        let persistent = Fake(0, 0, [0, 2, 0, 0, 0, 2]);
        assert!(drain_stale_rx(&persistent).is_err());
    }
}
