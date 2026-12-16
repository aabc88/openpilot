//! carrot 51058773 `canfd_signals.py`: optional Hyundai CAN-FD observations,
//! each with an explicit length and freshness.
use super::{parser_inputs::Channel, parser_inputs::Inputs, wire::Values, Error};

pub const EV4_STOP_MAX_AGE_NS: u64 = 60_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ev4StopMotion {
    pub wheel_stamp: u64,
    pub reversing: bool,
    pub stationary: bool,
    pub forward: bool,
}

/// carrot `fresh_values`: the message values when the parser has no bus timeout,
/// the last frame has `size` bytes and it arrived within `max_age` ns of `now`.
pub fn fresh_values(
    inputs: &Inputs,
    channel: Channel,
    name: &str,
    size: usize,
    now: u64,
    max_age: u64,
) -> Result<Option<Values>, Error> {
    if !inputs.message_fresh(channel, name, size, now, max_age) {
        return Ok(None);
    }
    inputs.values(channel, name).map(Some)
}

/// EV4 low-speed wheel direction and standstill observation from accepted ECAN
/// frames only. EV4 wheel speed is unsigned, including in D.
pub fn ev4_stop_motion(inputs: &Inputs, now: u64) -> Option<Ev4StopMotion> {
    if inputs.pt.dbc.names.get("WHEEL_SPEEDS") != Some(&0xA0)
        || inputs.pt.dbc.names.get("TCS") != Some(&0x175)
        || inputs.pt.dbc.names.get("ESP_STATUS") != Some(&0x60)
    {
        return None;
    }
    let _wheels =
        fresh_values(inputs, Channel::Pt, "WHEEL_SPEEDS", 24, now, EV4_STOP_MAX_AGE_NS).ok()??;
    let tcs = fresh_values(inputs, Channel::Pt, "TCS", 24, now, EV4_STOP_MAX_AGE_NS).ok()??;
    let esp = fresh_values(inputs, Channel::Pt, "ESP_STATUS", 32, now, EV4_STOP_MAX_AGE_NS).ok()??;
    let std_still = *tcs.get("ESC_StdStillVal")?;
    let avh = *esp.get("AVH_Sta")?;
    if !(std_still == 0. || std_still == 1.) || !(avh == 0. || avh == 1.) {
        return None;
    }
    let raw = inputs.pt.raw.get(&0xA0)?;
    if raw.len() != 24 {
        return None;
    }
    // kia_ev4_rx_bus0: WHEEL_DIRECTION_3 and _4 occupy bits 60..61 and 62..63.
    let directions = raw[7] >> 4;
    Some(Ev4StopMotion {
        wheel_stamp: inputs.stamp(Channel::Pt, "WHEEL_SPEEDS"),
        reversing: directions == 0xA,
        stationary: directions == 0 && std_still == 1.,
        forward: directions == 0x5,
    })
}

/// Front-corner BSD (0x1E5): `None` while the channel was never admitted; an
/// admitted channel that goes stale blocks both sides (loss is not clearance).
pub fn front_bsd(inputs: &Inputs, now: u64) -> Result<Option<[bool; 2]>, Error> {
    let Some(&(channel, name)) = inputs.captures.get("blindspots_front_corner_1") else {
        return Ok(None);
    };
    Ok(Some(
        match fresh_values(inputs, channel, name, 16, now, 150_000_000)? {
            Some(values) => [
                values.get("INDICATOR_LEFT").is_some_and(|v| *v != 0.),
                values.get("INDICATOR_RIGHT").is_some_and(|v| *v != 0.),
            ],
            None => [true, true],
        },
    ))
}

/// 0x125 carries an unsigned rate magnitude on the shared CAN-FD layout; its
/// direction comes from the same sensor's angle change.
#[derive(Default)]
pub struct SteeringRateSign {
    angle: Option<f64>,
    stamp: u64,
    sign: f64,
}

impl SteeringRateSign {
    pub fn update(&mut self, inputs: &Inputs, now: u64) -> Result<f64, Error> {
        let Some(values) = fresh_values(
            inputs,
            Channel::Pt,
            "STEERING_SENSORS",
            16,
            now,
            150_000_000,
        )?
        else {
            *self = Self::default();
            return Ok(0.);
        };
        let stamp = inputs.stamp(Channel::Pt, "STEERING_SENSORS");
        let angle = -values.get("STEERING_ANGLE").copied().unwrap_or(0.);
        if stamp > self.stamp {
            match self.angle {
                Some(previous) if stamp - self.stamp <= 150_000_000 => {
                    let delta = angle - previous;
                    if delta.abs() > 1e-3 {
                        self.sign = delta.signum();
                    }
                }
                _ => self.sign = 0.,
            }
            self.angle = Some(angle);
            self.stamp = stamp;
        }
        Ok(values.get("STEERING_RATE").copied().unwrap_or(0.) * self.sign)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::{
        bus::CanBus,
        cluster_buttons::checksum,
        config::CarConfig,
        flags as f,
        wire::{values, CanWriter},
    };
    use openpilot_can::{Frame, Packet};
    use std::path::Path;

    fn ev4_config() -> CarConfig {
        CarConfig {
            candidate: "KIA_EV4".into(),
            flags: f::CANFD,
            ext_flags: 0,
            bsm: true,
            longitudinal: true,
            pcm: false,
            wheel_speed_factor: 1.,
            wheelbase: 2.756,
            steer_ratio: 16.,
            bus: CanBus {
                ecan: 0,
                acan: 1,
                cam: 2,
            },
            kick: false,
            kick_no_lever: false,
            kick_alt_stalk: false,
            kick_no_stock: false,
            classic_cgw: false,
        }
    }

    fn wheel_frame(writer: &mut CanWriter, direction: u8) -> Frame {
        let mut frame = writer.frame("WHEEL_SPEEDS", 0, &Values::new(), None).unwrap();
        frame.data[7] = direction;
        let crc = checksum(frame.address, &frame.data).to_le_bytes();
        frame.data[..2].copy_from_slice(&crc);
        frame
    }

    #[test]
    fn ev4_stop_motion_checks_directions_freshness_length_and_signal_values() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let mut inputs = Inputs::new(&path, &ev4_config(), 0).unwrap();
        for name in ["WHEEL_SPEEDS", "TCS", "ESP_STATUS"] {
            inputs.pt.add(name, None, false, 0).unwrap();
        }
        let mut writer = CanWriter::from_dbc(std::sync::Arc::clone(&inputs.pt.dbc));
        let mut now = 1_000_000_000_u64;

        for direction in [0x00_u8, 0x20, 0x50, 0x60, 0x80, 0x90, 0xa0, 0xaf, 0xf0] {
            now += 20_000_000;
            let frames = vec![
                wheel_frame(&mut writer, direction),
                writer
                    .frame("TCS", 0, &values(&[("ESC_StdStillVal", 1.)]), None)
                    .unwrap(),
                writer
                    .frame("ESP_STATUS", 0, &values(&[("AVH_Sta", 0.)]), None)
                    .unwrap(),
            ];
            inputs
                .update(&[Packet {
                    mono_time: now,
                    frames,
                }])
                .unwrap();
            assert_eq!(
                ev4_stop_motion(&inputs, now),
                Some(Ev4StopMotion {
                    wheel_stamp: now,
                    reversing: matches!(direction, 0xa0 | 0xaf),
                    stationary: direction == 0x00,
                    forward: direction == 0x50,
                }),
                "direction={direction:#x}"
            );
        }

        // Exact 60 ms boundary is fresh; 60 ms + 1 ns is stale.
        assert!(ev4_stop_motion(&inputs, now + EV4_STOP_MAX_AGE_NS).is_some());
        assert!(ev4_stop_motion(&inputs, now + EV4_STOP_MAX_AGE_NS + 1).is_none());
        // Future timestamp (now < stamp) is rejected.
        assert!(ev4_stop_motion(&inputs, now - 1).is_none());

        // ESC_StdStillVal = 2 or AVH_Sta = 2 -> invalid -> None.
        now += 20_000_000;
        inputs
            .update(&[Packet {
                mono_time: now,
                frames: vec![
                    wheel_frame(&mut writer, 0x00),
                    writer
                        .frame("TCS", 0, &values(&[("ESC_StdStillVal", 2.)]), None)
                        .unwrap(),
                    writer
                        .frame("ESP_STATUS", 0, &values(&[("AVH_Sta", 0.)]), None)
                        .unwrap(),
                ],
            }])
            .unwrap();
        assert!(ev4_stop_motion(&inputs, now).is_none());

        // Wrong frame length (truncated raw) -> None.
        now += 20_000_000;
        inputs
            .update(&[Packet {
                mono_time: now,
                frames: vec![
                    wheel_frame(&mut writer, 0x50),
                    writer
                        .frame("TCS", 0, &values(&[("ESC_StdStillVal", 0.)]), None)
                        .unwrap(),
                    writer
                        .frame("ESP_STATUS", 0, &values(&[("AVH_Sta", 1.)]), None)
                        .unwrap(),
                ],
            }])
            .unwrap();
        assert!(ev4_stop_motion(&inputs, now).is_some());
        inputs.pt.raw.get_mut(&0xA0).unwrap().pop();
        assert!(ev4_stop_motion(&inputs, now).is_none());
    }
}
