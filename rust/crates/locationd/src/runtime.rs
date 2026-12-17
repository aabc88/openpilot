use crate::{bridge::ffi, loop_state::LoopState, types::Event, wire, Error};
use openpilot_logging::{
    log_site,
    producer::{Factory, Logger},
    record::{Level, Record},
};
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::{Options, Poll},
};
use openpilot_msgq::Subscriber;
use std::{
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

fn timespec_to_ns(tv_sec: i64, tv_nsec: i64) -> u64 {
    u64::try_from(i128::from(tv_sec) * 1_000_000_000 + i128::from(tv_nsec))
        .expect("nonnegative monotonic clock fits u64 nanoseconds")
}
pub fn monotonic_ns() -> u64 {
    let value = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    timespec_to_ns(i64::from(value.tv_sec), i64::from(value.tv_nsec))
}
pub fn monotonic() -> f64 {
    let value = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    value.tv_sec as f64 + value.tv_nsec as f64 * 1e-9
}
fn flag(name: &str) -> Result<bool, Error> {
    let value = match std::env::var(name) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => "0".into(),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(Error::Contract("non-UTF8 environment flag"))
        }
    };
    Ok(value
        .trim()
        .parse::<i64>()
        .map_err(|_| Error::Contract("environment flag must be an integer"))?
        != 0)
}
fn subscribe(name: &str) -> Result<Subscriber, Error> {
    let service =
        openpilot_messaging::services::lookup(name).ok_or(Error::Contract("sensor service"))?;
    Ok(Subscriber::for_runtime(name, false, service.queue_size)?)
}
fn drain(socket: &mut Subscriber) -> Result<Vec<Event>, Error> {
    let mut events = Vec::new();
    while let Some(bytes) = socket.receive(Duration::ZERO)? {
        events.push(wire::decode(&bytes)?);
    }
    Ok(events)
}
fn emit_logs(logger: &mut Logger, logs: &mut Vec<(String, String)>) -> Result<(), Error> {
    for (level, text) in std::mem::take(logs) {
        let level = match level.as_str() {
            "warning" => Level::Warning,
            "error" => Level::Error,
            _ => return Err(Error::Contract("estimator log level")),
        };
        logger.emit(log_site!(), Record::text(level, text))?;
    }
    Ok(())
}
pub fn run(mut remaining: Option<u64>) -> Result<(), Error> {
    ffi::configure_scheduler(!Path::new("/TICI").is_file())?;
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let mut publisher = PubMaster::for_runtime(&["livePose"])?;
    let mut subscriber = SubMaster::for_runtime(
        &["carState", "liveCalibration", "cameraOdometry"],
        Options {
            poll: Poll::One("cameraOdometry".into()),
            ..Options::default()
        },
    )?;
    let mut acceleration = subscribe("accelerometer")?;
    let mut gyroscope = subscribe("gyroscope")?;
    let params = openpilot_params::Params::for_runtime()?;
    let mut state = LoopState::new(flag("DEBUG")?, flag("SIMULATION")?)?;
    let mut logger = Factory::for_runtime()?.logger();
    let initial = match params.get("LocationFilterInitialState") {
        Ok(value) => value.filter(|bytes| !bytes.is_empty()),
        Err(openpilot_params::Error::Io(_)) => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(bytes) = initial {
        let _ = state.apply_initial_state(&bytes)?;
        emit_logs(&mut logger, &mut state.estimator.logs)?;
    }
    while !stop.load(Ordering::Relaxed) {
        subscriber.update(Duration::from_millis(100))?;
        let acceleration = drain(&mut acceleration)?;
        let gyroscope = drain(&mut gyroscope)?;
        let output = state.step(&subscriber.state, &acceleration, &gyroscope, monotonic)?;
        emit_logs(&mut logger, &mut state.estimator.logs)?;
        if let Some(output) = output {
            if let Some(diagnostic) = output.diagnostic {
                println!("{diagnostic}");
                std::io::stdout().flush()?;
            }
            publisher.send("livePose", &wire::encode(&output.pose, monotonic_ns())?)?;
            if let Some(count) = &mut remaining {
                *count -= 1;
                if *count == 0 {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{monotonic_ns, timespec_to_ns};
    use crate::{types::Pose, wire};
    use openpilot_cereal::log_capnp::event;

    #[test]
    fn monotonic_ns_preserves_nanosecond_precision_above_f64_exact_limit() {
        let secs = 10_000_000_i64;
        let t0 = timespec_to_ns(secs, 123_456_789);
        let t1 = timespec_to_ns(secs, 123_456_790);
        assert!(t0 > (1_u64 << 53));
        assert_eq!(t0, 10_000_000_123_456_789);
        assert_eq!(t1, 10_000_000_123_456_790);
        assert_eq!(t1 - t0, 1);

        let lossy = ((secs as f64 + 1_f64 * 1e-9) * 1e9) as u64;
        let exact = timespec_to_ns(secs, 1);
        assert_eq!(exact, 10_000_000_000_000_001);
        assert_ne!(lossy, exact);

        let multi_year = timespec_to_ns(100_000_000, 7);
        assert_eq!(multi_year, 100_000_000_000_000_007);
        let pose = Pose {
            x: [0.0; 18],
            std: [1.0; 18],
            observations: [[0.0; 3]; 4],
            errors: [[0.0; 3]; 4],
            debug: false,
            timestamp: 0,
            filter_valid: true,
            sensors_valid: true,
            inputs_valid: true,
            posenet_valid: true,
        };
        let encoded = wire::encode(&pose, multi_year).expect("encode livePose");
        let reader = capnp::serialize::read_message(
            encoded.as_slice(),
            capnp::message::ReaderOptions::new(),
        )
        .expect("decode livePose");
        let root = reader
            .get_root::<event::Reader<'_>>()
            .expect("read event root");
        assert_eq!(root.get_log_mono_time(), multi_year);

        let now0 = monotonic_ns();
        let now1 = monotonic_ns();
        assert!(now1 >= now0);
    }
}
