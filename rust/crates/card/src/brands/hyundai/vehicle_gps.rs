//! Receive-only vehicle-position continuity; not an OEM satellite-fix flag.
//!
//! Ported from `opendbc/car/hyundai/vehicle_gps.py` (including GV80 PE `0x2D2`/`0x2D3`).

use openpilot_can::{dbc::Dbc, parser::Parser};
use openpilot_cereal::car_capnp::car_state;

const TIMEOUT: f64 = 2.5;
const CANFD_COORD_SCALE: f64 = 180.0 / ((1u64 << 31) as f64);
const CANFD_HEADING_SCALE: f64 = 360.0 / 65536.0;

pub const MESSAGE: &str = "VEHICLE_POSITION_374";
pub const CANFD_MESSAGE: &str = "CANFD_VEHICLE_POSITION_206";
pub const HIGH_RATE_MESSAGE: &str = "VEHICLE_POSITION_2D2";
pub const HIGH_RATE_HEADING_MESSAGE: &str = "VEHICLE_HEADING_2D3";

fn is_close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs())
}

pub fn supported(dbc: &Dbc) -> bool {
    let Ok(message) = dbc.message(MESSAGE) else {
        return false;
    };
    message.address == 0x374
        && message.size == 8
        && [("LATITUDE", 0), ("LONGITUDE", 32)]
            .iter()
            .all(|(name, bit)| {
                message.signals.iter().any(|s| {
                    s.name == *name
                        && s.start_bit == *bit
                        && s.size == 32
                        && s.little_endian
                        && !s.signed
                        && s.factor == 1e-6
                        && s.offset == 0.
                })
            })
}

pub fn supports_canfd(dbc: &Dbc) -> bool {
    let Ok(message) = dbc.message(CANFD_MESSAGE) else {
        return false;
    };
    message.address == 0x206
        && message.size == 32
        && [("LATITUDE", 128), ("LONGITUDE", 160)]
            .iter()
            .all(|(name, bit)| {
                message.signals.iter().any(|s| {
                    s.name == *name
                        && s.start_bit == *bit
                        && s.size == 32
                        && s.little_endian
                        && s.signed
                        && is_close(s.factor, CANFD_COORD_SCALE)
                        && s.offset == 0.
                })
            })
        && message.signals.iter().any(|s| {
            s.name == "HEADING"
                && s.start_bit == 192
                && s.size == 16
                && s.little_endian
                && !s.signed
                && is_close(s.factor, CANFD_HEADING_SCALE)
                && s.offset == 0.
        })
}

pub fn supports_high_rate(dbc: &Dbc) -> bool {
    let Ok(message) = dbc.message(HIGH_RATE_MESSAGE) else {
        return false;
    };
    message.address == 0x2d2
        && message.size == 8
        && [("LATITUDE", 0), ("LONGITUDE", 32)]
            .iter()
            .all(|(name, bit)| {
                message.signals.iter().any(|s| {
                    s.name == *name
                        && s.start_bit == *bit
                        && s.size == 32
                        && s.little_endian
                        && s.signed
                        && is_close(s.factor, CANFD_COORD_SCALE)
                        && s.offset == 0.
                })
            })
}

pub fn supports_high_rate_heading(dbc: &Dbc) -> bool {
    let Ok(message) = dbc.message(HIGH_RATE_HEADING_MESSAGE) else {
        return false;
    };
    message.address == 0x2d3
        && message.size == 8
        && message.signals.iter().any(|s| {
            s.name == "HEADING"
                && s.start_bit == 0
                && s.size == 16
                && s.little_endian
                && !s.signed
                && is_close(s.factor, CANFD_HEADING_SCALE)
                && s.offset == 0.
        })
}

pub fn supports_any(dbc: &Dbc) -> bool {
    supported(dbc) || supports_canfd(dbc) || supports_high_rate(dbc)
}

pub fn register(parser: &mut Parser, now: u64) -> Result<(), openpilot_can::Error> {
    if supported(&parser.dbc) {
        parser.add(MESSAGE, Some(f64::NAN), false, now)?;
    }
    if supports_canfd(&parser.dbc) {
        parser.add(CANFD_MESSAGE, Some(f64::NAN), false, now)?;
    }
    if supports_high_rate(&parser.dbc) {
        parser.add(HIGH_RATE_MESSAGE, Some(f64::NAN), false, now)?;
        if let Some(state) = parser.states.get_mut(&0x2d2) {
            state.enforce_size = true;
        }
    }
    if supports_high_rate_heading(&parser.dbc) {
        parser.add(HIGH_RATE_HEADING_MESSAGE, Some(f64::NAN), false, now)?;
        if let Some(state) = parser.states.get_mut(&0x2d3) {
            state.enforce_size = true;
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct Fix {
    pub available: bool,
    pub valid: bool,
    pub latitude: f64,
    pub longitude: f64,
    pub sample_mono_time: u64,
    pub heading_deg: f64,
    pub heading_valid: bool,
}

impl Fix {
    pub fn write(&self, mut out: car_state::vehicle_gps::Builder<'_>) {
        out.set_available(self.available);
        out.set_valid(self.valid);
        out.set_latitude(self.latitude);
        out.set_longitude(self.longitude);
        out.set_sample_mono_time(self.sample_mono_time);
        out.set_heading_deg(self.heading_deg as f32);
        out.set_heading_valid(self.heading_valid);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Legacy,
    Canfd,
    HighRate,
}

#[derive(Default)]
pub struct VehicleGps {
    stamp: u64,
    tick: u64,
    heading_stamp: u64,
    point: Option<[f64; 2]>,
    runs: u8,
    travel: f64,
    frozen_travel: f64,
    heading: f64,
    accepted: bool,
    frozen: bool,
    active_source: Option<Source>,
}

fn age(now: u64, then: u64) -> f64 {
    (now as i128 - then as i128) as f64 / 1e9
}

fn displacement(a: [f64; 2], b: [f64; 2]) -> (f64, f64) {
    let dy = (b[0] - a[0]).to_radians() * 6_371_000.;
    let dx = (b[1] - a[1]).to_radians() * 6_371_000. * ((a[0] + b[0]) / 2.).to_radians().cos();
    (dx.hypot(dy), dx.atan2(dy).to_degrees().rem_euclid(360.))
}

fn decode_signed_coords(raw: &[u8], offset: usize) -> Option<[f64; 2]> {
    let raw_lat = i32::from_le_bytes(raw.get(offset..offset + 4)?.try_into().ok()?);
    let raw_lon = i32::from_le_bytes(raw.get(offset + 4..offset + 8)?.try_into().ok()?);
    if matches!(raw_lat, -1 | i32::MAX | i32::MIN) || matches!(raw_lon, -1 | i32::MAX | i32::MIN) {
        return None;
    }
    let lat = f64::from(raw_lat) * CANFD_COORD_SCALE;
    let lon = f64::from(raw_lon) * CANFD_COORD_SCALE;
    if !(lat.is_finite() && lon.is_finite() && lat.abs() <= 85.05112878 && lon.abs() <= 180.) {
        return None;
    }
    if lat.abs() < 1e-4 && lon.abs() < 1e-4 {
        return None;
    }
    Some([lat, lon])
}

fn decode_native_heading(raw_heading: u16) -> Option<f64> {
    (raw_heading != 0xffff)
        .then(|| (f64::from(raw_heading) * CANFD_HEADING_SCALE).rem_euclid(360.0))
}

impl VehicleGps {
    fn reset_tracking(&mut self) {
        self.stamp = 0;
        self.heading_stamp = 0;
        self.point = None;
        self.runs = 0;
        self.travel = 0.;
        self.frozen_travel = 0.;
        self.heading = 0.;
        self.accepted = false;
        self.frozen = false;
    }

    fn step_fix(
        &mut self,
        now: u64,
        stamp: u64,
        fresh: bool,
        min_elapsed: f64,
        decoded: Option<([f64; 2], Option<(f64, u64)>)>,
        speed: f64,
        reverse: bool,
    ) -> Fix {
        let dt = if self.tick > 0 {
            age(now, self.tick)
        } else {
            0.
        };
        self.tick = now;
        let speed_ok = speed.is_finite() && (0. ..=90.).contains(&speed);
        if !(0. ..=TIMEOUT).contains(&dt) || !speed_ok {
            self.runs = 0;
            self.accepted = false;
        }
        if speed_ok && (0. ..=TIMEOUT).contains(&dt) {
            self.travel += speed * dt;
            self.frozen_travel += speed * dt;
        }
        if stamp != self.stamp {
            let elapsed = age(stamp, self.stamp);
            self.stamp = stamp;
            let (point, native_heading) = match decoded {
                Some((p, h)) => (Some(p), h),
                None => (None, None),
            };
            let (distance, course) = self
                .point
                .zip(point)
                .map_or((0., 0.), |(old, new)| displacement(old, new));
            let consistent = self.point.is_some()
                && (min_elapsed..=TIMEOUT).contains(&elapsed)
                && distance <= (90. * elapsed).min(15. + 2. * self.travel);
            if let (Some(point), true, true) = (point, fresh, speed_ok) {
                self.runs = if consistent {
                    (self.runs + 1).min(3)
                } else {
                    1
                };
                if self.point != Some(point) {
                    self.frozen_travel = 0.;
                }
                self.frozen = self.frozen_travel > 15.;
                if let Some((native, hdg_stamp)) = native_heading.filter(|_| !reverse) {
                    if consistent && self.runs >= 3 {
                        self.heading = native;
                        self.heading_stamp = hdg_stamp;
                    } else if !consistent {
                        self.heading_stamp = 0;
                    }
                } else if consistent && self.runs >= 3 && distance >= 5. && speed >= 2. && !reverse
                {
                    self.heading = course;
                    self.heading_stamp = stamp;
                } else if !consistent {
                    self.heading_stamp = 0;
                }
                self.point = Some(point);
                self.accepted = self.runs >= 3;
            } else {
                self.point = None;
                self.runs = 0;
                self.heading_stamp = 0;
                self.accepted = false;
            }
            self.travel = 0.;
        }
        let valid = fresh && self.accepted && speed_ok && !self.frozen;
        if !fresh {
            self.runs = 0;
            self.accepted = false;
            self.heading_stamp = 0;
        }
        let heading_valid = valid
            && !reverse
            && self.heading_stamp > 0
            && (0. ..=if speed < 0.5 { 30. } else { TIMEOUT })
                .contains(&age(now, self.heading_stamp));
        let point = self.point.unwrap_or([0., 0.]);
        Fix {
            available: self.stamp > 0,
            valid,
            latitude: point[0],
            longitude: point[1],
            sample_mono_time: self.stamp,
            heading_deg: self.heading,
            heading_valid,
        }
    }

    pub fn update_parser(&mut self, pt: &Parser, speed: f64, reverse: bool) -> Fix {
        let has_legacy = supported(&pt.dbc);
        let has_canfd = supports_canfd(&pt.dbc);
        let has_high_rate = supports_high_rate(&pt.dbc);
        if !(has_legacy || has_canfd || has_high_rate) {
            return Fix::default();
        }
        let now = pt.last_update;
        let bus_timeout = pt.bus_timeout();
        let stamp_of = |addr: u32| -> u64 {
            pt.states
                .get(&addr)
                .and_then(|s| s.timestamps.back())
                .copied()
                .unwrap_or(0)
        };
        let is_fresh =
            |stamp: u64| stamp > 0 && (0. ..=TIMEOUT).contains(&age(now, stamp)) && !bus_timeout;

        let legacy_stamp = if has_legacy { stamp_of(0x374) } else { 0 };
        let canfd_stamp = if has_canfd { stamp_of(0x206) } else { 0 };
        let high_rate_stamp = if has_high_rate { stamp_of(0x2d2) } else { 0 };

        let (source, stamp, fresh, min_elapsed) = if is_fresh(high_rate_stamp) {
            (Source::HighRate, high_rate_stamp, true, 0.05)
        } else if is_fresh(legacy_stamp) {
            (Source::Legacy, legacy_stamp, true, 0.5)
        } else if is_fresh(canfd_stamp) {
            (Source::Canfd, canfd_stamp, true, 0.05)
        } else {
            let source = self.active_source.unwrap_or(if has_high_rate {
                Source::HighRate
            } else if has_legacy {
                Source::Legacy
            } else {
                Source::Canfd
            });
            let stamp = match source {
                Source::HighRate => high_rate_stamp,
                Source::Legacy => legacy_stamp,
                Source::Canfd => canfd_stamp,
            };
            let min_elapsed = if source == Source::Legacy { 0.5 } else { 0.05 };
            (source, stamp, false, min_elapsed)
        };

        if self.active_source != Some(source) {
            self.reset_tracking();
            self.active_source = Some(source);
        }

        let decoded = if stamp != self.stamp {
            match source {
                Source::Legacy => pt.raw.get(&0x374).and_then(|raw| {
                    if raw.len() != 8 {
                        return None;
                    }
                    let lat = f64::from(u32::from_le_bytes(raw[..4].try_into().ok()?)) / 1e6;
                    let lon = f64::from(u32::from_le_bytes(raw[4..8].try_into().ok()?)) / 1e6;
                    if lat > 0. && lat <= 85.05112878 && lon > 0. && lon <= 180. {
                        Some(([lat, lon], None))
                    } else {
                        None
                    }
                }),
                Source::Canfd => pt.raw.get(&0x206).and_then(|raw| {
                    if raw.len() != 32 {
                        return None;
                    }
                    let point = decode_signed_coords(raw, 16)?;
                    let raw_heading = u16::from_le_bytes(raw[24..26].try_into().ok()?);
                    let heading = decode_native_heading(raw_heading).map(|h| (h, stamp));
                    Some((point, heading))
                }),
                Source::HighRate => pt.raw.get(&0x2d2).and_then(|raw| {
                    if raw.len() != 8 {
                        return None;
                    }
                    let point = decode_signed_coords(raw, 0)?;
                    let hdg_stamp = stamp_of(0x2d3);
                    let heading = pt
                        .raw
                        .get(&0x2d3)
                        .filter(|d| {
                            d.len() == 8
                                && hdg_stamp > 0
                                && (0. ..=TIMEOUT).contains(&age(now, hdg_stamp))
                        })
                        .and_then(|d| {
                            let raw_h = u16::from_le_bytes(d[..2].try_into().ok()?);
                            decode_native_heading(raw_h).map(|h| (h, hdg_stamp))
                        });
                    Some((point, heading))
                }),
            }
        } else {
            None
        };

        self.step_fix(now, stamp, fresh, min_elapsed, decoded, speed, reverse)
    }

    pub fn update(
        &mut self,
        now: u64,
        stamp: u64,
        bus_timeout: bool,
        raw: &[u8],
        speed: f64,
        reverse: bool,
    ) -> Fix {
        let fresh = stamp > 0 && (0. ..=TIMEOUT).contains(&age(now, stamp)) && !bus_timeout;
        let decoded = if raw.len() == 8 {
            let lat = f64::from(u32::from_le_bytes(raw[..4].try_into().unwrap())) / 1e6;
            let lon = f64::from(u32::from_le_bytes(raw[4..].try_into().unwrap())) / 1e6;
            if lat > 0. && lat <= 85.05112878 && lon > 0. && lon <= 180. {
                Some(([lat, lon], None))
            } else {
                None
            }
        } else {
            None
        };
        self.step_fix(now, stamp, fresh, 0.5, decoded, speed, reverse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::{Frame, Packet};
    use std::sync::Arc;

    #[test]
    fn dbc_profile_is_verified_by_layout_and_not_vehicle_name() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let source = std::fs::read_to_string(path).unwrap();
        assert!(supported(&Dbc::parse("any-car", &source).unwrap()));
        for source in [
            source.replace(
                "BO_ 884 VEHICLE_POSITION_374: 8",
                "BO_ 885 VEHICLE_POSITION_374: 8",
            ),
            source.replace(
                "SG_ LATITUDE : 0|32@1+ (0.000001,0)",
                "SG_ LATITUDE : 0|32@1- (0.000001,0)",
            ),
        ] {
            assert!(!supported(
                &Dbc::parse("HYUNDAI IONIQ 5 PE", &source).unwrap()
            ));
        }
    }

    fn bytes(lat: f64, lon: f64) -> Vec<u8> {
        [(lat * 1e6).round() as u32, (lon * 1e6).round() as u32]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect()
    }

    #[test]
    fn requires_three_consistent_samples_and_rejects_stale_and_frozen_positions() {
        let mut gps = VehicleGps::default();
        for second in 1..=3 {
            let fix = gps.update(
                second * 1_000_000_000,
                second * 1_000_000_000,
                false,
                &bytes(37. + second as f64 * 0.0001, 127.),
                10.,
                false,
            );
            assert_eq!(fix.valid, second == 3);
            assert_eq!(fix.heading_valid, second == 3);
        }
        let last = bytes(37.0003, 127.);
        assert!(
            !gps.update(6_000_000_001, 3_000_000_000, false, &last, 10., false)
                .valid
        );
        assert!(
            !gps.update(7_000_000_000, 7_000_000_000, false, &last, 10., false)
                .valid
        );
        assert!(
            !gps.update(8_000_000_000, 8_000_000_000, false, &last, 10., false)
                .valid
        );
    }

    #[test]
    fn highway_motion_between_samples_is_not_a_frozen_coordinate() {
        let mut gps = VehicleGps::default();
        for second in 1..=4 {
            let fix = gps.update(
                second * 1_000_000_000,
                second * 1_000_000_000,
                false,
                &bytes(37. + second as f64 * 0.0003, 127.),
                33.,
                false,
            );
            assert_eq!(fix.valid, second >= 3);
        }
        let fix = gps.update(
            5_000_000_000,
            5_000_000_000,
            false,
            &bytes(37.0015, 127.),
            33.,
            true,
        );
        assert!(fix.valid);
        assert!(!fix.heading_valid);
    }

    #[test]
    fn invalid_speed_raw_length_jump_or_bus_timeout_cannot_produce_a_fix() {
        for (raw, speed, timeout) in [
            (bytes(37., 127.), f64::NAN, false),
            (vec![0; 7], 0., false),
            (bytes(37., 127.), 0., true),
            (bytes(0., 127.), 0., false),
        ] {
            let fix = VehicleGps::default().update(
                1_000_000_000,
                1_000_000_000,
                timeout,
                &raw,
                speed,
                false,
            );
            assert!(!fix.valid);
        }
    }

    #[test]
    fn gv80_pe_high_rate_2d2_2d3_overrides_legacy_374_with_native_heading() {
        let pe_dbc_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_gv80_pe.dbc");
        let base_dbc_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let combined = format!(
            "{}\n{}",
            std::fs::read_to_string(&base_dbc_path).unwrap(),
            std::fs::read_to_string(&pe_dbc_path).unwrap()
        );
        let dbc = Arc::new(Dbc::parse("hyundai_canfd_gv80_pe_test", &combined).unwrap());
        assert!(supported(&dbc));
        assert!(supports_high_rate(&dbc));
        assert!(supports_high_rate_heading(&dbc));

        let mut parser = Parser::new(dbc, 0, 0);
        register(&mut parser, 0).unwrap();
        assert!(parser.states[&0x2d2].enforce_size);
        assert!(parser.states[&0x2d3].enforce_size);

        // Recorded 2027MY GV80 PE 0x2D2 + 0x2D3 frames from test_genesis_gv80_pe.py.
        let pe_gps_2d2 = [0xb2u8, 0xb6, 0x2b, 0x19, 0x87, 0xae, 0x9d, 0x5b];
        let pe_hdg_2d3 = [0x20u8, 0x37, 0x15, 0x05, 0x00, 0x00, 0x00, 0x00];
        let mut gps = VehicleGps::default();
        let mut fix = Fix::default();
        for i in 0..3u64 {
            let t = 1_400_000_000 + i * 100_000_000;
            parser
                .update(&[Packet {
                    mono_time: t,
                    frames: vec![
                        Frame {
                            address: 0x2d2,
                            data: pe_gps_2d2.to_vec(),
                            bus: 0,
                        },
                        Frame {
                            address: 0x2d3,
                            data: pe_hdg_2d3.to_vec(),
                            bus: 0,
                        },
                    ],
                }])
                .unwrap();
            fix = gps.update_parser(&parser, 0.0, false);
        }
        assert!(fix.valid);
        assert!(fix.heading_valid);
        assert!((fix.latitude - 35.396376).abs() < 1e-4);
        assert!((fix.longitude - 128.834918).abs() < 1e-4);
        assert!((fix.heading_deg - 77.52).abs() < 0.1);
    }
}
