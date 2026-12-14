//! Offline peer of ssikssik_sensor_compare.py. No device I/O or publishers.
use openpilot_sensord::{
    sensor::{Kind, Sensor, Source},
    Bus, Clock, Error,
};
use serde_json::{from_value, json, Value};
use std::io;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Sample {
    status: u8,
    raw: [u8; 6],
}
impl Bus for Sample {
    fn read(&mut self, reg: u8, length: usize) -> std::result::Result<Vec<u8>, Error> {
        match (reg, length) {
            (0x1e, 1) => Ok(vec![self.status]),
            (0x28 | 0x22, 6) => Ok(self.raw.to_vec()),
            (0x20, 2) => Ok(self.raw[..2].to_vec()),
            _ => Err(Error::Contract("unexpected read")),
        }
    }
    fn write(&mut self, _: u8, _: u8) -> std::result::Result<(), Error> {
        Err(Error::Contract("unexpected write"))
    }
}

struct FixedClock;
impl Clock for FixedClock {
    fn monotonic(&mut self) -> f64 {
        1.0
    }
    fn monotonic_ns(&mut self) -> i128 {
        1_000_000_000
    }
    fn realtime_ns(&mut self) -> i128 {
        1_000_000_000
    }
    fn sleep(&mut self, _: f64) {}
}

// Advance simulated time only when the serial receiver would sleep.
struct Replies {
    chunks: std::vec::IntoIter<Vec<u8>>,
    seconds: f64,
}
type UbxResult<T> = std::result::Result<T, openpilot_ublox::Error>;
impl openpilot_ublox::pigeon::Platform for Replies {
    fn receive(&mut self) -> UbxResult<Vec<u8>> {
        Ok(self.chunks.next().unwrap_or_default())
    }
    fn monotonic(&mut self) -> f64 {
        self.seconds
    }
    fn sleep(&mut self, seconds: f64) -> UbxResult<()> {
        self.seconds += seconds;
        Ok(())
    }
    fn log(&mut self, _: &str, _: &str) -> UbxResult<()> {
        Ok(())
    }
    fn send(&mut self, _: &[u8]) -> UbxResult<()> {
        Err(openpilot_ublox::Error::Malformed("unexpected send"))
    }
    fn baud(&mut self, _: u32) -> UbxResult<()> {
        Err(openpilot_ublox::Error::Malformed("unexpected baud change"))
    }
    fn power(&mut self, _: bool) -> UbxResult<()> {
        Err(openpilot_ublox::Error::Malformed("unexpected power change"))
    }
    fn current_time(&mut self) -> UbxResult<Option<Vec<u8>>> {
        Ok(None)
    }
    fn token(&mut self) -> UbxResult<Option<String>> {
        Ok(None)
    }
    fn assist(&mut self, _: &str) -> UbxResult<Vec<Vec<u8>>> {
        Err(openpilot_ublox::Error::Malformed("unexpected assistance"))
    }
}

fn compare(mode: &str, data: Value) -> Result<Value> {
    let mut out = Vec::new();
    match mode {
        "sensord" => {
            let rows: Vec<(Kind, Source, u8, [u8; 6])> = from_value(data)?;
            for (kind, source, status, raw) in rows {
                let mut sensor = Sensor::new(kind, Sample { status, raw });
                sensor.source = source;
                out.push(
                    match sensor.get_event(&mut FixedClock, Some(1_000_000_000)) {
                        Ok(event) => json!(openpilot_sensord::wire::encode(kind, &event, 1)?),
                        Err(Error::DataNotReady) => Value::Null,
                        Err(e) => return Err(e.into()),
                    },
                );
            }
        }
        "qcomgpsd" => {
            use openpilot_qcomgpsd::framing::{decode, encode};
            for payload in from_value::<Vec<Vec<u8>>>(data)? {
                let mut frame = encode(&payload);
                let decoded = decode(&frame)?;
                let encoded = json!(frame);
                *frame.first_mut().ok_or("missing byte")? ^= 1;
                out.push(json!([encoded, decoded, decode(&frame).is_err()]));
            }
        }
        "pigeond-ack" => {
            use openpilot_ublox::{
                commands::{UBLOX_ACK, UBLOX_NACK},
                pigeon::Pigeon,
            };
            for chunks in from_value::<Vec<Vec<Vec<u8>>>>(data)? {
                let platform = Replies {
                    chunks: chunks.into_iter(),
                    seconds: 0.,
                };
                let mut receiver = Pigeon { platform };
                out.push(match receiver.wait_ack(UBLOX_ACK, UBLOX_NACK) {
                    Ok(ack) => json!(ack),
                    Err(openpilot_ublox::Error::Timeout) => Value::Null,
                    Err(e) => return Err(e.into()),
                });
            }
        }
        "qcomgpsd-position" => {
            use openpilot_qcomgpsd::decode::Log;
            for row in from_value::<Vec<Vec<u8>>>(data)? {
                let packet = Log::parse(&row)?.publication(1)?;
                out.push(json!(packet.map(|p| (p.topic, p.bytes))));
            }
        }
        "pigeond" => {
            for raw in from_value::<Vec<Vec<u8>>>(data)? {
                out.push(json!(openpilot_ublox::pigeon::add_checksum(raw)));
            }
        }
        "ubloxd" => {
            let streams: Vec<Vec<(f64, Vec<u8>)>> = from_value(data)?;
            for chunks in streams {
                let mut parser = openpilot_ublox::parser::Parser::default();
                let mut stream = Vec::new();
                for (time, chunk) in chunks {
                    let mut packets = Vec::new();
                    for frame in parser.framer.add_data(time, &chunk) {
                        let msg = parser.parse_frame(&frame, 1)?.map(|p| (p.service, p.bytes));
                        packets.push((frame, msg));
                    }
                    stream.push(packets);
                }
                out.push(json!(stream));
            }
        }
        "locationd" => {
            use openpilot_locationd::{estimator::Estimator, wire};
            let mut est = Estimator::new(true)?;
            for bytes in from_value::<Vec<Vec<u8>>>(data)? {
                let e = wire::decode(&bytes)?;
                let status = est.handle(e.log_time_ns as f64 * 1e-9, e.input)?;
                let packet = wire::encode(&est.pose(true, true, true)?, 1)?;
                out.push(json!([status as i32, packet]));
            }
        }
        "paramsd" => {
            use openpilot_paramsd::{estimator::Estimator, wire};
            let (car, events): (Vec<u8>, Vec<Vec<u8>>) = from_value(data)?;
            let cp = wire::car(&car)?;
            let mut est = Estimator::new(&cp, cp.ratio, 1., 0., None, cp.center_to_front_ratio())?;
            for bytes in events {
                est.handle(wire::decode(&bytes)?)?;
                out.push(json!(wire::encode(&est.parameters(true, true)?, 1)?));
            }
        }
        "calibrationd" => {
            use openpilot_calibrationd::{wire, Calibrator, Limits, Odometry, Seed};
            let mut cal = Calibrator::new(Limits::mici(), Seed::default())?;
            type Row = (f64, [Vec<f64>; 6]);
            for (speed, [trans, rot, wide, trans_std, road, road_std]) in
                from_value::<Vec<Row>>(data)?
            {
                cal.v_ego = speed;
                let update = cal.update(&Odometry {
                    trans,
                    rot,
                    wide,
                    trans_std,
                    road,
                    road_std,
                })?;
                out.push(json!([update.rpy.is_some(), wire::encode(&cal, 1, true)?]));
            }
        }
        "lagd" => {
            use openpilot_lagd::{estimate::Delay, smoothing};
            type Row = (Vec<f64>, Vec<f64>, Vec<bool>);
            for (x, y, mask) in from_value::<Vec<Row>>(data)? {
                let mut d = Delay::new(x.len(), 0.05, (0.15, 1.))?;
                let x = smoothing::masked(&x, &mask, (5, 1.))?;
                let y = smoothing::masked(&y, &mask, (5, 1.))?;
                let e = d.estimate(&x, &y, &mask)?;
                out.push(json!([e.delay, e.correlation, e.confidence]));
            }
        }
        _ => return Err("unknown service".into()),
    }
    if out.is_empty() {
        return Err("empty test set".into());
    }
    Ok(Value::Array(out))
}

fn main() -> Result<()> {
    let mode = std::env::args().nth(1).ok_or("missing service")?;
    let data = serde_json::from_reader(io::stdin().lock())?;
    serde_json::to_writer(io::stdout().lock(), &compare(&mode, data)?)?;
    Ok(())
}
