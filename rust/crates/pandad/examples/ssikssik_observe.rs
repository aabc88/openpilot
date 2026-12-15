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
    if h.controls_allowed != 0
        || h.faults != 0
        || h.fault_status != 0
        || h.safety_rx_checks_invalid != 0
        || h.safety_param != 0
        || u16::from(h.safety_model) != u16::from(SafetyModel::NoOutput)
    {
        return Err("Panda is not in healthy noOutput mode".into());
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

fn sample(reader: &impl Reader, decoder: &mut Decoder, counts: &mut [u64; 4]) -> Result<()> {
    let mut bytes = [0; RECEIVE_SIZE];
    let n = reader.frames(&mut bytes)?;
    let mut frames = vec![];
    let data = bytes.get(..n).ok_or("invalid transfer size")?;
    if !decoder.push(data, &mut frames)? {
        return Err("invalid CAN checksum".into());
    }
    for frame in frames {
        let count = counts
            .get_mut(usize::try_from(frame.src)?)
            .ok_or("unexpected bus or transmitted CAN echo")?;
        *count += 1;
    }
    Ok(())
}

// A second reader can consume frames intended for the running daemon.
// Linux truncates comm to 15 bytes. Check again during the observation.
fn competing(name: &str) -> bool {
    [
        "manager",
        "manager.py",
        "openpilot-manager",
        "pandad",
        "_pandad",
        "pandad.py",
        "openpilot-pandad",
        "obdd",
        "openpilot-obdd",
        "card",
        "openpilot-card",
        "ssikssik_observe",
    ]
    .iter()
    .any(|s| name == *s || name == &s[..s.len().min(15)])
}

fn require_idle() -> Result<()> {
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        match fs::read_to_string(entry.path().join("comm")) {
            Ok(s) if competing(s.trim_end()) => return Err("another board user is running".into()),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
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
    println!("noOutput, received per bus: {counts:?}");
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
}
