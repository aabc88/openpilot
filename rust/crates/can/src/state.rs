use crate::{dbc::Message, Diagnostic, Error};
use num_bigint::BigInt;
use num_traits::{One, ToPrimitive};
use serde::Serialize;
use std::collections::VecDeque;

#[derive(Debug, Serialize)]
pub struct MessageState {
    pub address: u32,
    pub name: String,
    pub ignore_alive: bool,
    pub ignore_checksum: bool,
    pub ignore_counter: bool,
    pub enforce_size: bool,
    pub frequency: f64,
    pub timeout_threshold: f64,
    pub values: Vec<f64>,
    pub all_values: Vec<Vec<f64>>,
    pub timestamps: VecDeque<u64>,
    pub counter: BigInt,
    pub counter_fail: u8,
    pub first_seen: u64,
    pub last_warning: u64,
}

impl MessageState {
    pub fn new(message: &Message, frequency: Option<f64>, now: u64) -> Self {
        let mut state = Self {
            address: message.address,
            name: message.name.clone(),
            ignore_alive: frequency.is_some_and(f64::is_nan),
            ignore_checksum: false,
            ignore_counter: false,
            enforce_size: false,
            frequency: frequency.filter(|f| *f > 0.).unwrap_or(0.),
            timeout_threshold: (1e9 / frequency.filter(|f| *f > 0.).unwrap_or(1.)) * 10.,
            values: Vec::new(),
            all_values: Vec::new(),
            timestamps: VecDeque::with_capacity(500),
            counter: BigInt::from(0),
            counter_fail: 0,
            first_seen: now,
            last_warning: 0,
        };
        state.values.resize(message.signals.len(), 0.);
        state
            .all_values
            .resize_with(message.signals.len(), Vec::new);
        state
    }

    pub fn parse(
        &mut self,
        message: &Message,
        packet: (u64, &[u8]),
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<bool, Error> {
        let (nanos, data) = packet;
        if self.enforce_size && data.len() != message.size {
            return Ok(false);
        }
        if self.first_seen == 0 {
            self.first_seen = nanos;
        }
        let mut values = Vec::with_capacity(message.signals.len());
        let mut checksum_failed = false;
        let mut counter_failed = false;
        for signal in &message.signals {
            let raw = signal.raw(data)?;
            // Source checks checksum/counter against the signed raw value, not physical value.
            let mut signed = raw.clone();
            if signal.signed {
                let sign = (&signed >> (signal.size - 1)) & BigInt::one();
                signed -= sign << signal.size;
            }
            if !self.ignore_checksum && signal.kind.is_checksum() {
                let expected = signal
                    .kind
                    .compute(self.address, signal, &mut data.to_vec())?;
                if signed != BigInt::from(expected) {
                    checksum_failed = true;
                    self.log(
                        nanos,
                        format!("checksum failed: received {signed:#x}, calculated {expected:#x}"),
                        diagnostics,
                    );
                }
            }
            if !self.ignore_counter
                && signal.kind == crate::checksum::Kind::Counter
                && !self.update_counter(&signed, signal.size)
            {
                counter_failed = true;
            }
            values.push(signal.physical(&raw)?);
        }
        if checksum_failed || counter_failed {
            return Ok(false);
        }
        self.values = values;
        for (all, value) in self.all_values.iter_mut().zip(&self.values) {
            all.push(*value);
        }
        if self.timestamps.len() == 500 {
            self.timestamps.pop_front();
        }
        self.timestamps.push_back(nanos);
        if self.frequency < 1e-5 && self.timestamps.len() >= 3 {
            let first = self.timestamps.front().copied().ok_or(Error::Numeric)?;
            let dt = (i128::from(nanos) - i128::from(first))
                .to_f64()
                .ok_or(Error::Numeric)?
                * 1e-9;
            if (dt > 1. || self.timestamps.len() >= 500) && dt != 0. {
                self.frequency =
                    (f64::from(u32::try_from(self.timestamps.len()).map_err(|_| Error::Numeric)?)
                        / dt)
                        .min(100.);
                self.timeout_threshold = (1e9 / self.frequency) * 10.;
            }
        }
        Ok(true)
    }

    pub fn update_counter(&mut self, count: &BigInt, size: usize) -> bool {
        if (&self.counter + 1) & ((BigInt::one() << size) - 1) != *count {
            self.counter_fail = (self.counter_fail + 1).min(5);
        } else if self.counter_fail > 0 {
            self.counter_fail -= 1;
        }
        self.counter = count.clone();
        self.counter_fail < 5
    }

    pub fn valid(&self, nanos: u64) -> bool {
        if self.ignore_alive {
            return true;
        }
        let Some(last) = self.timestamps.back() else {
            return self.first_seen != 0
                && nanos
                    .checked_sub(self.first_seen)
                    .is_some_and(|age| age < 2_000_000_000);
        };
        let age = i128::from(nanos) - i128::from(*last);
        age.to_f64()
            .is_some_and(|age| age <= self.timeout_threshold)
    }

    pub(crate) fn log(&mut self, nanos: u64, reason: String, diagnostics: &mut Vec<Diagnostic>) {
        if i128::from(nanos) - i128::from(self.last_warning) >= 1_000_000_000 {
            diagnostics.push(Diagnostic {
                address: self.address,
                message: format!("CANParser: {:#x} {} {reason}", self.address, self.name),
            });
            self.last_warning = nanos;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_grace_only_covers_two_seconds_from_registration() {
        let msg = Message {
            name: "Test".into(),
            address: 245,
            size: 8,
            signals: vec![],
        };
        let registered = 5_000_000_000;
        let state = MessageState::new(&msg, Some(10.), registered);
        assert!(!state.valid(0));
        assert!(!state.valid(registered - 1));
        assert!(state.valid(registered));
        assert!(state.valid(registered + 1_999_999_999));
        assert!(!state.valid(registered + 2_000_000_000));
        assert!(!MessageState::new(&msg, Some(10.), 0).valid(1));
        assert!(MessageState::new(&msg, Some(f64::NAN), registered).valid(0));
    }

    #[test]
    fn enforce_size_rejects_mismatched_dlc_without_touching_state() {
        let msg = Message {
            name: "CORNER_RADAR_235_OBJECTS_235".into(),
            address: 0x235,
            size: 32,
            signals: vec![crate::signal::Signal {
                name: "OBJ_QUAL_LEVEL".into(),
                start_bit: 24,
                msb: 30,
                lsb: 24,
                size: 7,
                signed: false,
                factor: 1.,
                offset: 0.,
                little_endian: true,
                kind: crate::checksum::Kind::Default,
            }],
        };
        let mut diagnostics = Vec::new();
        let mut enforced = MessageState::new(&msg, Some(33.), 0);
        enforced.enforce_size = true;

        let mut short = vec![0u8; 8];
        short[3] = 55;
        assert!(!enforced
            .parse(&msg, (1_000_000_000, &short), &mut diagnostics)
            .unwrap());
        assert_eq!(enforced.first_seen, 0);
        assert!(enforced.timestamps.is_empty());
        assert_eq!(enforced.values[0], 0.);

        let long = vec![0u8; 64];
        assert!(!enforced
            .parse(&msg, (1_050_000_000, &long), &mut diagnostics)
            .unwrap());
        assert_eq!(enforced.first_seen, 0);

        let mut exact = vec![0u8; 32];
        exact[3] = 72;
        assert!(enforced
            .parse(&msg, (1_100_000_000, &exact), &mut diagnostics)
            .unwrap());
        assert_eq!(enforced.first_seen, 1_100_000_000);
        assert_eq!(enforced.timestamps.len(), 1);
        assert_eq!(enforced.values[0], 72.);

        // Default (enforce_size = false) preserves backwards compatibility for shorter frames.
        let mut permissive = MessageState::new(&msg, Some(33.), 0);
        assert!(!permissive.enforce_size);
        assert!(permissive
            .parse(&msg, (1_200_000_000, &short), &mut diagnostics)
            .unwrap());
        assert_eq!(permissive.values[0], 55.);
    }
}
