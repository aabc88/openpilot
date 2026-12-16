//! File-only diagnostic for an EV4 segment starting mid-drive. The first full
//! scheduler period is calibration data. Never seed from a scored publication.
use super::{audit, car_control, CanAudit, Frame, Result};
use openpilot_can::packer::Packer;
use std::collections::BTreeMap;

const PERIOD: usize = 1000;

#[derive(Default, serde::Serialize)]
pub(super) struct Window {
    pub truncated_zstd: bool,
    pub tail_bytes: usize,
    pub leading_controls: usize,
    pub trailing_controls: usize,
    pub prefix: usize,
    pub next_phase: Option<usize>,
    pub counters: usize,
    pub can: CanAudit,
    pub commands: usize,
    pub command_differences: usize,
    pub activation_differences: usize,
    #[serde(skip)]
    timing: Vec<bool>,
    #[serde(skip)]
    latest: BTreeMap<u32, Vec<u8>>,
    #[serde(skip)]
    last_output: Option<u64>,
}

fn phase(samples: &[bool]) -> Result<usize> {
    // camera_steering has a 40-tick field change once per 1000 ticks. Require
    // the whole circular pattern, including its negative observations.
    if samples.len() != PERIOD {
        return Err("incomplete EV4 period".into());
    }
    let start = (0..PERIOD)
        .find(|&i| samples[i] && !samples[(i + PERIOD - 1) % PERIOD])
        .ok_or("no EV4 phase marker")?;
    if (0..PERIOD).any(|i| samples[(start + i) % PERIOD] != (i < 40)) {
        return Err("ambiguous EV4 phase marker".into());
    }
    Ok((PERIOD - start) % PERIOD)
}

impl Window {
    pub fn agrees(&self) -> bool {
        self.can.ticks > 0
            && self.commands > 0
            && self.command_differences == 0
            && self.activation_differences == 0
            && self.can.different_ticks == 0
            && self.can.reordered_ticks == 0
    }

    pub fn command(
        &mut self,
        calculated: car_control::Reader<'_>,
        logged: car_control::Reader<'_>,
    ) -> Result<()> {
        if self.prefix == PERIOD {
            self.commands += 1;
            self.activation_differences += usize::from(
                calculated.get_lat_active() != logged.get_lat_active()
                    || calculated.get_long_active() != logged.get_long_active(),
            );
            let a = calculated.get_actuators()?;
            let b = logged.get_actuators()?;
            self.command_differences += usize::from(
                a.get_steering_angle_deg() != b.get_steering_angle_deg()
                    || a.get_accel() != b.get_accel()
                    || a.get_a_target() != b.get_a_target(),
            );
        }
        Ok(())
    }

    pub fn complete_input(&mut self, complete: bool, started: bool) -> Result<bool> {
        if !complete {
            if started {
                self.trailing_controls += 1;
            } else {
                self.leading_controls += 1;
            }
        } else if self.trailing_controls > 0 {
            return Err("missing input inside EV4 window".into());
        }
        Ok(complete)
    }

    pub fn observe(
        &mut self,
        packer: &mut Packer,
        frame: &mut u32,
        driver: f64,
        expected: &[Frame],
        actual: &[Frame],
        window: audit::Window,
    ) -> Result<()> {
        if !window.applied
            || window.legacy
            || self
                .last_output
                .is_some_and(|last| window.output <= last || window.output - last > 100_000_000)
        {
            return Err("missing or invalid EV4 window receipt".into());
        }
        self.last_output = Some(window.output);
        if self.prefix == PERIOD {
            return self
                .can
                .compare_window(expected, actual, &packer.dbc, window);
        }
        let mut marker = None;
        for f in expected {
            let Some(msg) = packer.dbc.messages.get(&f.address) else {
                continue;
            };
            if msg.size != f.data.len() {
                return Err("invalid EV4 prefix frame length".into());
            }
            if f.bus == 2 && msg.name == "MDPS" {
                let s = msg
                    .signals
                    .iter()
                    .find(|s| s.name == "STEERING_COL_TORQUE")
                    .ok_or("missing MDPS signal")?;
                let delta = s.physical(&s.raw(&f.data)?)? - driver;
                if !matches!(delta, 0. | 220.) || marker.replace(delta == 220.).is_some() {
                    return Err("invalid MDPS sample".into());
                }
            }
            if msg.signals.iter().any(|s| s.counter()) {
                self.latest.insert(f.address, f.data.clone());
            }
        }
        self.timing.push(marker.ok_or("no MDPS sample")?);
        self.prefix += 1;
        if self.prefix == PERIOD {
            let offset = phase(&self.timing)?;
            for (id, data) in &self.latest {
                let s = packer.dbc.messages[id]
                    .signals
                    .iter()
                    .find(|s| s.counter())
                    .ok_or("missing counter")?;
                let modulus = 1u32
                    .checked_shl(s.size.try_into()?)
                    .ok_or("unsupported counter width")?;
                packer.counters.insert(*id, (s.raw(data)? + 1u8) % modulus);
            }
            self.counters = self.latest.len();
            self.next_phase = Some(offset);
            *frame = u32::try_from(PERIOD + offset)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_exactly_one_complete_period() {
        for offset in [0, 1, 118, 999] {
            let mut samples: Vec<_> = (0..PERIOD).map(|i| (i + offset) % PERIOD < 40).collect();
            assert_eq!(phase(&samples).unwrap(), offset);
            assert!(phase(&samples[1..]).is_err());
            samples[27] = !samples[27];
            assert!(phase(&samples).is_err());
        }
        assert!(phase(&[false; PERIOD]).is_err());
    }
    #[test]
    fn suffix_difference_is_not_used_as_a_new_counter_seed() {
        use openpilot_can::dbc::Dbc;
        let dbc = Dbc::parse(
            "test",
            r#"BO_ 234 MDPS: 2 XXX
 SG_ STEERING_COL_TORQUE : 0|8@1+ (1,0) [0|255] "" XXX
 SG_ COUNTER : 8|8@1+ (1,0) [0|255] "" XXX"#,
        )
        .unwrap();
        let mut packer = Packer::new(dbc.into());
        let mut frame = 0;
        let mut w = Window::default();
        for i in 0..PERIOD + 2 {
            let expected = Frame {
                address: 234,
                bus: 2,
                data: vec![
                    if i < 40 { 220 } else { 0 },
                    if i < PERIOD { 255 } else { 11 },
                ],
            };
            let mut actual = expected.clone();
            if i == PERIOD + 1 {
                actual.data[1] = 12;
            }
            w.observe(
                &mut packer,
                &mut frame,
                0.,
                &[expected],
                &[actual],
                audit::Window {
                    applied: true,
                    output: i as u64 + 1,
                    ..Default::default()
                },
            )
            .unwrap();
            if i == PERIOD - 1 {
                assert_eq!(frame, 1000);
                assert_eq!(packer.counters[&234], 0u8.into());
                packer.counters.insert(234, 11u8.into());
            }
        }
        assert_eq!(w.can.ticks, 2);
        assert_eq!(w.can.different_ticks, 1);
        assert_eq!(packer.counters[&234], 11u8.into());
        assert!(!w.agrees());
    }
    #[test]
    fn missing_reference_inside_window_is_fatal() {
        let mut w = Window::default();
        assert!(!w.complete_input(false, false).unwrap());
        assert!(w.complete_input(true, false).unwrap());
        assert!(!w.complete_input(false, true).unwrap());
        assert!(w.complete_input(true, true).is_err());
        assert_eq!((w.leading_controls, w.trailing_controls), (1, 1));
    }
}
