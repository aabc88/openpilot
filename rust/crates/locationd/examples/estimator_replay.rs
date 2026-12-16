//! Offline only. Feed a time-ordered stream of unpacked Cap'n Proto events
//! to an isolated simulator. Only the four estimator inputs are published.
//! With a dedicated locationd + paramsd pair, --wait-parameters keeps
//! the next frame's sensors out of the current camera cycle. Do not use
//! this mode to benchmark unconstrained service throughput.
use capnp::{message, serialize};
use openpilot_cereal::log_capnp::event;
use openpilot_messaging::{
    runtime::{PubMaster, SubMaster},
    state::{Options, Poll},
};
use rustix::time::{clock_gettime, ClockId};
use std::{env, error::Error, io, sync::mpsc, thread, time::Duration};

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

// About 800 ms at a combined 320 Hz. A stalled input
// pipe or filesystem must not block the timed sender for every packet.
const PREFETCH: usize = 256;
struct Packet {
    index: usize,
    target: u64,
    bytes: Vec<u8>,
}

fn prepare(mut input: impl io::Read, tx: mpsc::SyncSender<Packet>) -> Result<(), Box<dyn Error>> {
    let mut delta = None;
    let mut previous = 0;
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
        if tx
            .send(Packet {
                index,
                target,
                bytes,
            })
            .is_err()
        {
            break;
        }
    }
    Ok(())
}

fn wait_parameters(sm: &mut SubMaster, after: u64) -> Result<(), Box<dyn Error>> {
    let deadline = after + 1_000_000_000;
    loop {
        let remaining = deadline.saturating_sub(now());
        if remaining == 0 {
            return Err("timed out waiting for liveParameters after cameraOdometry".into());
        }
        sm.update(Duration::from_nanos(remaining))?;
        let topic = sm.state.topic("liveParameters")?;
        // Invalid startup packets also complete a cycle. Never treat them
        // as valid estimates or wait for validity before sending more input.
        if topic.updated && topic.log_mono_time >= after {
            return Ok(());
        }
    }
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
    let mut args = env::args().skip(1);
    let mut parameters = match args.next().as_deref() {
        None => None,
        Some("--wait-parameters") if args.next().is_none() => Some(SubMaster::for_runtime(
            &["liveParameters"],
            Options {
                poll: Poll::One("liveParameters".into()),
                ..Options::default()
            },
        )?),
        _ => return Err("usage: estimator_replay [--wait-parameters]".into()),
    };
    let (tx, rx) = mpsc::sync_channel(PREFETCH);
    let producer =
        thread::spawn(move || prepare(io::stdin().lock(), tx).map_err(|e| e.to_string()));
    let mut sent = [0_u64; 4];
    let mut late = 0;
    let mut max_response = 0;
    for Packet {
        index,
        target,
        bytes,
    } in rx
    {
        let wait = target.saturating_sub(now());
        if wait > 0 {
            thread::sleep(Duration::from_nanos(wait));
        }
        let dispatch = now();
        late = late.max(dispatch.saturating_sub(target));
        pm.send(names[index], &bytes)?;
        sent[index] += 1;
        if index == 0 {
            if let Some(sm) = &mut parameters {
                wait_parameters(sm, dispatch)?;
                max_response = max_response.max(now().saturating_sub(dispatch));
            }
        }
    }
    producer.join().map_err(|_| "input thread panicked")??;
    if parameters.is_some() {
        eprintln!("max_parameter_response_ns={max_response}");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: u64, camera: bool) -> Vec<u8> {
        let mut msg = message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_log_mono_time(ts);
        if camera {
            root.init_camera_odometry()
                .set_timestamp_eof(ts.saturating_sub(50));
        } else {
            root.init_gyroscope()
                .set_timestamp(ts.saturating_sub(10) as i64);
        }
        serialize::write_message_to_words(&msg)
    }

    #[test]
    fn prefetch_preserves_order_age_and_missing_samples() {
        // No accelerometer, and no gyro between the final two cameras.
        let bytes = [sample(100, false), sample(200, true), sample(300, true)].concat();
        let (tx, rx) = mpsc::sync_channel(PREFETCH);
        prepare(bytes.as_slice(), tx).unwrap();
        let packets: Vec<_> = rx.into_iter().collect();
        assert_eq!(packets.len(), 3);
        for (j, packet) in packets.iter().enumerate() {
            assert_eq!(packet.target - packets[0].target, j as u64 * 100);
            let message =
                serialize::read_message(packet.bytes.as_slice(), message::ReaderOptions::new())
                    .unwrap();
            let root = message.get_root::<event::Reader>().unwrap();
            assert_eq!(root.get_log_mono_time(), packet.target);
            match root.which().unwrap() {
                event::Gyroscope(sensor) => {
                    assert_eq!((j, packet.index), (0, 3));
                    assert_eq!(sensor.unwrap().get_timestamp() as u64, packet.target - 10);
                }
                event::CameraOdometry(camera) => {
                    assert_eq!(packet.index, 0);
                    assert_eq!(camera.unwrap().get_timestamp_eof(), packet.target - 50);
                }
                _ => panic!("unexpected input"),
            }
        }
    }

    #[test]
    fn bad_stream_is_not_reported_as_normal_eof() {
        for bytes in [
            sample(0, true),
            [sample(201, false), sample(200, true)].concat(),
            sample(100, false)[..10].to_vec(),
        ] {
            let (tx, _rx) = mpsc::sync_channel(PREFETCH);
            assert!(prepare(bytes.as_slice(), tx).is_err());
        }
    }
}
