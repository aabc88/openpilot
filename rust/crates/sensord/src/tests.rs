use crate::{
    loops::{Interrupt, Poll, Sink},
    sensor::{Event, Kind, Sensor, Value},
    Bus, Clock, Error,
};
struct TestClock(f64, i128);
impl Clock for TestClock {
    fn monotonic(&mut self) -> f64 {
        self.0
    }
    fn monotonic_ns(&mut self) -> i128 {
        (self.0 * 1e9) as i128
    }
    fn realtime_ns(&mut self) -> i128 {
        self.monotonic_ns() + self.1
    }
    fn sleep(&mut self, _: f64) {}
}
struct TestBus;
impl Bus for TestBus {
    fn read(&mut self, reg: u8, _: usize) -> Result<Vec<u8>, Error> {
        Ok(match reg {
            0x0f => vec![0x6a],
            0x1e => vec![3],
            0x28 | 0x22 => vec![0, 128, 0, 0, 0, 64],
            _ => vec![0],
        })
    }
    fn write(&mut self, _: u8, _: u8) -> Result<(), Error> {
        Ok(())
    }
}
#[test]
fn signed_samples_and_settling_when_native_boundaries_are_absent() {
    let mut sensor = Sensor::new(Kind::Accelerometer, TestBus);
    let mut clock = TestClock(1., 1_000_000_000);
    sensor.init(&mut clock, None).expect("chip ID");
    let event = sensor.get_event(&mut clock, Some(55)).expect("event");
    let Value::Acceleration(values) = event.value else {
        panic!("acceleration required")
    };
    assert_eq!(values, [0., 19.62, 9.81]);
    assert_eq!(event.timestamp, 55);
    assert!(!sensor.valid(&mut clock));
    clock.0 = 1.5;
    assert!(!sensor.valid(&mut clock));
    clock.0 = 1.500001;
    assert!(sensor.valid(&mut clock));
    let encoded = crate::wire::encode(Kind::Accelerometer, &event, 66).expect("encode");
    let reader =
        capnp::serialize::read_message(encoded.as_slice(), capnp::message::ReaderOptions::new())
            .expect("decode");
    let root = reader
        .get_root::<openpilot_cereal::log_capnp::event::Reader<'_>>()
        .expect("event root");
    assert!(root.get_valid());
    assert_eq!(root.get_log_mono_time(), 66);
    let openpilot_cereal::log_capnp::event::Which::Accelerometer(sensor) =
        root.which().expect("union")
    else {
        panic!("accelerometer required")
    };
    assert_eq!(sensor.expect("sensor").get_timestamp(), 55);
}

#[derive(Default)]
struct Capture(Vec<(Kind, i64, u64)>);
impl Sink for Capture {
    fn send(&mut self, kind: Kind, event: &Event, sent: u64) -> Result<(), Error> {
        self.0.push((kind, event.timestamp, sent));
        Ok(())
    }
    fn log(&mut self, _: &str, _: &str, _: Option<&Error>) -> Result<(), Error> {
        Ok(())
    }
}

fn data(stamp: u64) -> Poll {
    let mut event = vec![0; 16];
    event[..8].copy_from_slice(&stamp.to_ne_bytes());
    Poll::Data(event)
}

#[test]
fn imu_timeout_and_clock_jump_never_replay_the_previous_interrupt() {
    let mut clock = TestClock(1., 1_000_000_000);
    let mut irq = Interrupt::new(&mut clock);
    let mut accel = Sensor::new(Kind::Accelerometer, TestBus);
    let mut gyro = Sensor::new(Kind::Gyroscope, TestBus);
    let mut sensors = [&mut accel, &mut gyro];
    for sensor in &mut sensors {
        sensor.init(&mut clock, None).unwrap();
    }
    let mut capture = Capture::default();
    for (now, offset, poll) in [
        (1.25, 1, data(2_249_000_000)),
        (2., 1, data(2_999_000_000)),
        (2.25, 1, Poll::Timeout),
        (2.5, 2, data(4_499_000_000)),
        (3., 2, data(4_999_000_000)),
    ] {
        clock = TestClock(now, offset * 1_000_000_000);
        irq.step(poll, &mut sensors, &mut clock, &mut capture)
            .unwrap();
    }
    assert_eq!(
        capture.0,
        [
            (Kind::Accelerometer, 1_999_000_000, 2_000_000_000),
            (Kind::Gyroscope, 1_999_000_000, 2_000_000_000),
            (Kind::Accelerometer, 2_999_000_000, 3_000_000_000),
            (Kind::Gyroscope, 2_999_000_000, 3_000_000_000),
        ]
    );
}

#[test]
fn imu_rejects_reversed_duplicate_and_future_time_per_sensor() {
    let mut clock = TestClock(1., 1_000_000_000);
    let mut irq = Interrupt::new(&mut clock);
    let mut accel = Sensor::new(Kind::Accelerometer, TestBus);
    let mut gyro = Sensor::new(Kind::Gyroscope, TestBus);
    let mut capture = Capture::default();
    let mut step = |now, offset, stamp, both| {
        clock = TestClock(now, offset);
        let mut sensors = [&mut accel, &mut gyro];
        let n = if both { 2 } else { 1 };
        irq.step(data(stamp), &mut sensors[..n], &mut clock, &mut capture)
            .unwrap();
    };
    step(1., 1_000_000_000, 1_999_000_000, true); // settling
    step(2., 1_000_000_000, 2_999_000_000, true);
    // A sub-10ms offset change can reverse an increasing raw GPIO timestamp.
    step(2.01, 1_009_174_000, 3_008_000_000, true);
    step(2.02, 1_000_000_000, 3_018_000_000, false);
    step(2.03, 1_000_000_000, 3_010_109_000, true);
    step(2.04, 1_000_000_000, 3_018_000_000, true);
    step(2.05, 1_000_000_000, 4_000_000_000, true);
    step(2.06, 1_000_000_000, 3_059_000_000, true);
    let samples = |kind| {
        capture
            .0
            .iter()
            .filter(|v| v.0 == kind)
            .map(|v| v.1)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        samples(Kind::Accelerometer),
        [1_999_000_000, 2_018_000_000, 2_059_000_000]
    );
    assert_eq!(
        samples(Kind::Gyroscope),
        [1_999_000_000, 2_010_109_000, 2_018_000_000, 2_059_000_000]
    );
}
