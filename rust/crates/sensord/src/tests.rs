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

#[test]
fn imu_rejects_timestamp_equal_to_sent_and_message_time_preserves_ns_precision() {
    let mut clock = TestClock(1., 1_000_000_000);
    let mut irq = Interrupt::new(&mut clock);
    let mut accel = Sensor::new(Kind::Accelerometer, TestBus);
    let mut gyro = Sensor::new(Kind::Gyroscope, TestBus);
    let mut sensors = [&mut accel, &mut gyro];
    for sensor in &mut sensors {
        sensor.init(&mut clock, None).unwrap();
    }
    let mut capture = Capture::default();
    // Initial sample during settling period.
    irq.step(data(1_999_000_000), &mut sensors, &mut clock, &mut capture)
        .unwrap();
    assert!(capture.0.is_empty());

    // timestamp == sent (2_000_000_000 == 2_000_000_000) must be rejected (test_sensord.py:164).
    clock = TestClock(2., 1_000_000_000);
    irq.step(data(3_000_000_000), &mut sensors, &mut clock, &mut capture)
        .unwrap();
    assert!(capture.0.is_empty());

    // Strictly earlier by 1 ns (1_999_999_999 < 2_000_000_000) is accepted.
    irq.step(data(2_999_999_999), &mut sensors, &mut clock, &mut capture)
        .unwrap();
    assert_eq!(
        capture.0,
        [
            (Kind::Accelerometer, 1_999_999_999, 2_000_000_000),
            (Kind::Gyroscope, 1_999_999_999, 2_000_000_000),
        ]
    );

    // message_time uses integer monotonic_ns without f64 53-bit precision loss.
    struct ExactNsClock(i128);
    impl Clock for ExactNsClock {
        fn monotonic(&mut self) -> f64 {
            self.0 as f64 / 1e9
        }
        fn monotonic_ns(&mut self) -> i128 {
            self.0
        }
        fn realtime_ns(&mut self) -> i128 {
            self.0
        }
        fn sleep(&mut self, _: f64) {}
    }
    let high_precision = (1_i128 << 54) + 1;
    let mut exact = ExactNsClock(high_precision);
    assert_eq!(
        crate::clock::message_time(&mut exact).unwrap(),
        high_precision as u64
    );
    let mut negative = ExactNsClock(-1);
    assert!(crate::clock::message_time(&mut negative).is_err());
}

#[test]
fn lsm_self_test_pass_and_fail_bounds() {
    struct SelfTestBus {
        chip_id: u8,
        self_test_reg: u8,
        off_raw: [i16; 3],
        on_raw: [i16; 3],
        writes: Vec<(u8, u8)>,
    }
    impl SelfTestBus {
        fn new(off_raw: [i16; 3], on_raw: [i16; 3]) -> Self {
            Self {
                chip_id: 0x6a,
                self_test_reg: 0,
                off_raw,
                on_raw,
                writes: Vec::new(),
            }
        }
    }
    impl Bus for SelfTestBus {
        fn read(&mut self, reg: u8, _: usize) -> Result<Vec<u8>, Error> {
            Ok(match reg {
                0x0f => vec![self.chip_id],
                0x1e => vec![3],
                0x28 | 0x22 => {
                    let raw = if self.self_test_reg != 0 {
                        self.on_raw
                    } else {
                        self.off_raw
                    };
                    let mut out = Vec::with_capacity(6);
                    for v in raw {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                    out
                }
                _ => vec![0],
            })
        }
        fn write(&mut self, reg: u8, val: u8) -> Result<(), Error> {
            if reg == 0x14 {
                self.self_test_reg = val;
            }
            self.writes.push((reg, val));
            Ok(())
        }
    }

    let mut clock = TestClock(1., 0);

    // Accelerometer self-test pass (1000 * 0.122 = 122 mg, within [90, 1700]).
    let mut accel_ok = Sensor::new(
        Kind::Accelerometer,
        SelfTestBus::new([0, 0, 0], [1000, -1000, 1000]),
    );
    accel_ok.init(&mut clock, Some("1")).unwrap();
    assert!(accel_ok.bus.writes.contains(&(0x10, 0)));
    assert!(accel_ok.bus.writes.contains(&(0x14, 0)));

    // Accelerometer self-test fail: delta below 90 mg (100 * 0.122 = 12.2 mg).
    let mut accel_low = Sensor::new(
        Kind::Accelerometer,
        SelfTestBus::new([0, 0, 0], [100, 100, 100]),
    );
    assert!(matches!(
        accel_low.init(&mut clock, Some("1")),
        Err(Error::Sensor(_))
    ));

    // Accelerometer self-test fail: delta above 1700 mg (20000 * 0.122 = 2440 mg).
    let mut accel_high = Sensor::new(
        Kind::Accelerometer,
        SelfTestBus::new([0, 0, 0], [20000, 20000, 20000]),
    );
    assert!(matches!(
        accel_high.init(&mut clock, Some("1")),
        Err(Error::Sensor(_))
    ));

    // Gyroscope self-test pass (3000 * 70 = 210000 mdps, within [150000, 700000]).
    let mut gyro_ok = Sensor::new(
        Kind::Gyroscope,
        SelfTestBus::new([0, 0, 0], [3000, -3000, 3000]),
    );
    gyro_ok.init(&mut clock, Some("1")).unwrap();
    assert!(gyro_ok.bus.writes.contains(&(0x11, 0)));
    assert!(gyro_ok.bus.writes.contains(&(0x14, 0)));

    // Gyroscope self-test fail (1000 * 70 = 70000 mdps < 150000 mdps).
    let mut gyro_low = Sensor::new(
        Kind::Gyroscope,
        SelfTestBus::new([0, 0, 0], [1000, 1000, 1000]),
    );
    assert!(matches!(
        gyro_low.init(&mut clock, Some("1")),
        Err(Error::Sensor(_))
    ));

    // Temperature sensor does not support self-test.
    let mut temp = Sensor::new(Kind::TemperatureSensor, TestBus);
    assert!(matches!(
        temp.self_test(&mut clock, 1),
        Err(Error::Contract(_))
    ));
}
