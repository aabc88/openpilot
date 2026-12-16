//! Offline only. Feed a time-ordered stream of unpacked Cap'n Proto events
//! to an isolated simulator. Only the four estimator inputs are published.
use capnp::{message, serialize};
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::runtime::PubMaster;
use rustix::time::{clock_gettime, ClockId};
use std::{env, error::Error, io, thread, time::Duration};

fn now() -> u64 {
    let t = clock_gettime(ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

fn shift(time: u64, delta: i128) -> Result<u64, Box<dyn Error>> {
    if time == 0 {
        return Ok(0);
    }
    let shifted = u64::try_from(i128::from(time) + delta)?;
    if shifted == 0 {
        return Err("timestamp shifted to zero".into());
    }
    Ok(shifted)
}

fn main() -> Result<(), Box<dyn Error>> {
    let prefix = env::var("OPENPILOT_PREFIX")?;
    if env::var("SIMULATION")? != "1"
        || !prefix.starts_with("rust-probe-")
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("isolated simulation namespace required".into());
    }
    let names = ["cameraOdometry", "carState", "accelerometer", "gyroscope"];
    let mut pm = PubMaster::for_runtime(&names)?;
    let mut input = io::stdin().lock();
    let mut delta = None;
    let mut previous = 0;
    let mut sent = [0_u64; 4];
    let mut late = 0;
    while let Some(msg) = serialize::try_read_message(&mut input, message::ReaderOptions::new())? {
        let reader = msg.get_root::<event::Reader>()?;
        let index = match reader.which()? {
            event::CameraOdometry(_) => 0,
            event::CarState(_) => 1,
            event::Accelerometer(_) => 2,
            event::Gyroscope(_) => 3,
            _ => continue,
        };
        let ts = reader.get_log_mono_time();
        if ts == 0 || ts < previous {
            return Err("missing or decreasing event time".into());
        }
        previous = ts;
        let offset = *delta.get_or_insert_with(|| i128::from(now()) + 500_000_000 - i128::from(ts));
        let target = shift(ts, offset)?;
        let mut copy = message::Builder::new_default();
        copy.set_root(reader)?;
        let mut root = copy.get_root::<event::Builder>()?;
        root.set_log_mono_time(target);
        match root.which()? {
            event::CameraOdometry(camera) => {
                let mut c = camera?;
                let t = shift(c.reborrow().get_timestamp_eof(), offset)?;
                c.set_timestamp_eof(t);
            }
            event::Accelerometer(sensor) | event::Gyroscope(sensor) => {
                let mut s = sensor?;
                let t = shift(u64::try_from(s.reborrow().get_timestamp())?, offset)?;
                s.set_timestamp(i64::try_from(t)?);
            }
            event::CarState(_) => (),
            _ => unreachable!(),
        }
        let bytes = serialize::write_message_to_words(&copy);
        let wait = target.saturating_sub(now());
        if wait > 0 {
            thread::sleep(Duration::from_nanos(wait));
        }
        late = late.max(now().saturating_sub(target));
        pm.send(names[index], &bytes)?;
        sent[index] += 1;
    }
    eprintln!("sent={sent:?} max_lateness_ns={late}");
    if sent.contains(&0) {
        return Err("incomplete estimator inputs".into());
    }
    Ok(())
}

#[test]
fn preserve_sensor_age_and_uninitialized_times() {
    for offset in [-900, 900] {
        assert_eq!(shift(0, offset).unwrap(), 0);
        assert_eq!(
            shift(1010, offset).unwrap() - shift(1000, offset).unwrap(),
            10
        );
    }
    assert!(shift(100, -100).is_err());
    assert!(shift(100, -101).is_err());
    assert!(shift(u64::MAX, 1).is_err());
}
