use crate::health::{CanHealth, Health};
use openpilot_cereal::car_capnp::car_params::SafetyModel;
use serde::{Deserialize, Serialize};
use std::collections::{hash_map::Entry, HashMap};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Identity {
    pub hardware_type: u8,
    pub serial: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Input {
    pub onroad: bool,
    pub engaged: bool,
    pub spoofing_started: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Snapshot {
    pub identity: Identity,
    pub health: Health,
    pub can: [CanHealth; 3],
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Diagnostic<'a> {
    Checksum {
        index: usize,
        serial: &'a [u8],
        total: u16,
        delta: u32,
        baseline: bool,
        reset: Option<bool>,
    },
    HealthUnavailable,
    UnhealthyReconnect,
    NewPanda {
        serial: &'a [u8],
    },
}

pub trait Effects {
    type Error;
    fn identities(&self) -> &[Identity];
    fn health(&mut self, index: usize) -> Result<Option<Health>, Self::Error>;
    fn can_health(&mut self, index: usize, bus: u16) -> Result<Option<CanHealth>, Self::Error>;
    fn healthy(&self, index: usize) -> bool;
    fn set_safety(&mut self, index: usize, model: u16) -> Result<(), Self::Error>;
    fn set_power_saving(&mut self, index: usize, value: bool) -> Result<(), Self::Error>;
    fn publish(&mut self, states: &[Snapshot], valid: bool) -> Result<(), Self::Error>;
    fn list_usb(&mut self) -> Result<Vec<Vec<u8>>, Self::Error>;
    fn heartbeat(&mut self, index: usize, engaged: bool) -> Result<(), Self::Error>;
    fn request_exit(&mut self);
    fn diagnostic(&mut self, event: Diagnostic<'_>) -> Result<(), Self::Error>;
}

#[derive(Default)]
pub struct Publisher {
    checksums: HashMap<Vec<u8>, u16>,
}

impl Publisher {
    pub fn update<E: Effects>(
        &mut self,
        input: Input,
        effects: &mut E,
    ) -> Result<Option<bool>, E::Error> {
        let identities = effects.identities().to_vec();
        let red_panda_c3 = identities.len() == 2
            && identities[0].hardware_type == 6
            && identities[1].hardware_type == 7;
        let mut snapshots = Vec::with_capacity(identities.len());
        let mut ignition = false;
        for (index, identity) in identities.iter().enumerate() {
            let Some(mut health) = effects.health(index)? else {
                effects.diagnostic(Diagnostic::HealthUnavailable)?;
                return Ok(None);
            };
            let total = health.spi_checksum_errors;
            match self.checksums.entry(identity.serial.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(total);
                    effects.diagnostic(Diagnostic::Checksum {
                        index,
                        serial: &identity.serial,
                        total,
                        delta: 0,
                        baseline: true,
                        reset: None,
                    })?;
                }
                Entry::Occupied(mut entry) => {
                    if *entry.get() != total {
                        let reset = total < *entry.get();
                        let delta = if reset { total } else { total - *entry.get() };
                        effects.diagnostic(Diagnostic::Checksum {
                            index,
                            serial: &identity.serial,
                            total,
                            delta: u32::from(delta),
                            baseline: false,
                            reset: Some(reset),
                        })?;
                        entry.insert(total);
                    }
                }
            }
            let mut can = [CanHealth::default(); 3];
            for (bus, state) in (0_u16..3).zip(can.iter_mut()) {
                let Some(value) = effects.can_health(index, bus)? else {
                    effects.diagnostic(Diagnostic::HealthUnavailable)?;
                    return Ok(None);
                };
                *state = value;
            }
            if input.spoofing_started {
                health.ignition_line = 1;
            }
            if red_panda_c3 && identity.hardware_type == 6 {
                health.ignition_line = 0;
            }
            ignition |= health.ignition_line != 0 || health.ignition_can != 0;
            snapshots.push(Snapshot {
                identity: identity.clone(),
                health,
                can,
            });
        }

        let mut valid = true;
        for (index, snapshot) in snapshots.iter().enumerate() {
            let health = snapshot.health;
            if u16::from(health.safety_model) == u16::from(SafetyModel::Silent) {
                effects.set_safety(index, u16::from(SafetyModel::NoOutput))?;
            }
            if health.power_save != u8::from(!ignition) {
                effects.set_power_saving(index, !ignition)?;
            }
            if (!ignition || !input.onroad)
                && u16::from(health.safety_model) != u16::from(SafetyModel::NoOutput)
            {
                effects.set_safety(index, u16::from(SafetyModel::NoOutput))?;
            }
            valid &= effects.healthy(index);
        }
        effects.publish(&snapshots, valid)?;

        if !ignition {
            let mut healthy = true;
            for index in 0..identities.len() {
                healthy &= effects.healthy(index);
            }
            if !healthy {
                effects.diagnostic(Diagnostic::UnhealthyReconnect)?;
                effects.request_exit();
            } else if !input.onroad {
                for serial in effects.list_usb()? {
                    if !identities.iter().any(|identity| identity.serial == serial) {
                        effects.diagnostic(Diagnostic::NewPanda { serial: &serial })?;
                        effects.request_exit();
                        break;
                    }
                }
            }
        }
        for index in 0..identities.len() {
            effects.heartbeat(index, input.engaged)?;
        }
        Ok(Some(ignition))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Checksum {
            index: usize,
            serial: Vec<u8>,
            total: u16,
            delta: u32,
            baseline: bool,
            reset: Option<bool>,
        },
        HealthUnavailable,
        UnhealthyReconnect,
        NewPanda(Vec<u8>),
    }

    struct MockEffects {
        identities: Vec<Identity>,
        health: Vec<Option<Health>>,
        can_health: Vec<[Option<CanHealth>; 3]>,
        healthy: Vec<bool>,
        usb_serials: Vec<Vec<u8>>,
        safety_calls: Vec<(usize, u16)>,
        power_save_calls: Vec<(usize, bool)>,
        published: Vec<(Vec<Snapshot>, bool)>,
        heartbeats: Vec<(usize, bool)>,
        exit_requested: bool,
        diagnostics: Vec<Event>,
    }

    impl MockEffects {
        fn single(hardware_type: u8, serial: &[u8], health: Health) -> Self {
            Self {
                identities: vec![Identity {
                    hardware_type,
                    serial: serial.to_vec(),
                }],
                health: vec![Some(health)],
                can_health: vec![[Some(CanHealth::default()); 3]],
                healthy: vec![true],
                usb_serials: vec![serial.to_vec()],
                safety_calls: Vec::new(),
                power_save_calls: Vec::new(),
                published: Vec::new(),
                heartbeats: Vec::new(),
                exit_requested: false,
                diagnostics: Vec::new(),
            }
        }
    }

    impl Effects for MockEffects {
        type Error = &'static str;

        fn identities(&self) -> &[Identity] {
            &self.identities
        }

        fn health(&mut self, index: usize) -> Result<Option<Health>, Self::Error> {
            Ok(self.health[index])
        }

        fn can_health(&mut self, index: usize, bus: u16) -> Result<Option<CanHealth>, Self::Error> {
            Ok(self.can_health[index][usize::from(bus)])
        }

        fn healthy(&self, index: usize) -> bool {
            self.healthy[index]
        }

        fn set_safety(&mut self, index: usize, model: u16) -> Result<(), Self::Error> {
            self.safety_calls.push((index, model));
            Ok(())
        }

        fn set_power_saving(&mut self, index: usize, value: bool) -> Result<(), Self::Error> {
            self.power_save_calls.push((index, value));
            Ok(())
        }

        fn publish(&mut self, states: &[Snapshot], valid: bool) -> Result<(), Self::Error> {
            self.published.push((states.to_vec(), valid));
            Ok(())
        }

        fn list_usb(&mut self) -> Result<Vec<Vec<u8>>, Self::Error> {
            Ok(self.usb_serials.clone())
        }

        fn heartbeat(&mut self, index: usize, engaged: bool) -> Result<(), Self::Error> {
            self.heartbeats.push((index, engaged));
            Ok(())
        }

        fn request_exit(&mut self) {
            self.exit_requested = true;
        }

        fn diagnostic(&mut self, event: Diagnostic<'_>) -> Result<(), Self::Error> {
            let recorded = match event {
                Diagnostic::Checksum {
                    index,
                    serial,
                    total,
                    delta,
                    baseline,
                    reset,
                } => Event::Checksum {
                    index,
                    serial: serial.to_vec(),
                    total,
                    delta,
                    baseline,
                    reset,
                },
                Diagnostic::HealthUnavailable => Event::HealthUnavailable,
                Diagnostic::UnhealthyReconnect => Event::UnhealthyReconnect,
                Diagnostic::NewPanda { serial } => Event::NewPanda(serial.to_vec()),
            };
            self.diagnostics.push(recorded);
            Ok(())
        }
    }

    #[test]
    fn red_panda_c3_masks_dos_ignition_line_even_when_spoofing() {
        let no_output = u16::from(SafetyModel::NoOutput) as u8;
        let mut publisher = Publisher::default();
        let mut fx = MockEffects {
            identities: vec![
                Identity {
                    hardware_type: 6,
                    serial: b"dos".to_vec(),
                },
                Identity {
                    hardware_type: 7,
                    serial: b"red".to_vec(),
                },
            ],
            health: vec![
                Some(Health {
                    ignition_line: 1,
                    safety_model: no_output,
                    power_save: 1,
                    ..Health::default()
                }),
                Some(Health {
                    ignition_line: 0,
                    safety_model: no_output,
                    power_save: 1,
                    ..Health::default()
                }),
            ],
            can_health: vec![[Some(CanHealth::default()); 3]; 2],
            healthy: vec![true, true],
            usb_serials: vec![b"dos".to_vec(), b"red".to_vec()],
            safety_calls: Vec::new(),
            power_save_calls: Vec::new(),
            published: Vec::new(),
            heartbeats: Vec::new(),
            exit_requested: false,
            diagnostics: Vec::new(),
        };

        let ignition = publisher
            .update(
                Input {
                    onroad: true,
                    engaged: false,
                    spoofing_started: false,
                },
                &mut fx,
            )
            .unwrap();
        assert_eq!(ignition, Some(false));
        assert_eq!(fx.published[0].0[0].health.ignition_line, 0);
        assert_eq!(fx.published[0].0[1].health.ignition_line, 0);

        let spoofed = publisher
            .update(
                Input {
                    onroad: true,
                    engaged: true,
                    spoofing_started: true,
                },
                &mut fx,
            )
            .unwrap();
        assert_eq!(spoofed, Some(true));
        assert_eq!(fx.published[1].0[0].health.ignition_line, 0);
        assert_eq!(fx.published[1].0[1].health.ignition_line, 1);
    }

    #[test]
    fn tracks_spi_checksum_baseline_deltas_and_resets() {
        let mut publisher = Publisher::default();
        let mut fx = MockEffects::single(
            7,
            b"p0",
            Health {
                ignition_line: 1,
                safety_model: u16::from(SafetyModel::NoOutput) as u8,
                spi_checksum_errors: 10,
                ..Health::default()
            },
        );
        let input = Input {
            onroad: true,
            engaged: false,
            spoofing_started: false,
        };

        publisher.update(input, &mut fx).unwrap();
        assert_eq!(
            fx.diagnostics,
            vec![Event::Checksum {
                index: 0,
                serial: b"p0".to_vec(),
                total: 10,
                delta: 0,
                baseline: true,
                reset: None,
            }]
        );

        // Unchanged total emits no diagnostic.
        fx.diagnostics.clear();
        publisher.update(input, &mut fx).unwrap();
        assert!(fx.diagnostics.is_empty());

        // Monotonic increase reports positive delta with reset = Some(false).
        fx.health[0].as_mut().unwrap().spi_checksum_errors = 17;
        publisher.update(input, &mut fx).unwrap();
        assert_eq!(
            fx.diagnostics,
            vec![Event::Checksum {
                index: 0,
                serial: b"p0".to_vec(),
                total: 17,
                delta: 7,
                baseline: false,
                reset: Some(false),
            }]
        );

        // Drop in total reports counter reset with delta = new total.
        fx.diagnostics.clear();
        fx.health[0].as_mut().unwrap().spi_checksum_errors = 3;
        publisher.update(input, &mut fx).unwrap();
        assert_eq!(
            fx.diagnostics,
            vec![Event::Checksum {
                index: 0,
                serial: b"p0".to_vec(),
                total: 3,
                delta: 3,
                baseline: false,
                reset: Some(true),
            }]
        );
    }

    #[test]
    fn enforces_safety_power_save_and_health_unavailability_invariants() {
        let silent = u16::from(SafetyModel::Silent) as u8;
        let hyundai = u16::from(SafetyModel::HyundaiCanfd) as u8;
        let no_output = u16::from(SafetyModel::NoOutput);
        let mut publisher = Publisher::default();

        // Missing health aborts without publishing or sending heartbeat.
        let mut missing_health = MockEffects::single(7, b"p0", Health::default());
        missing_health.health[0] = None;
        assert_eq!(
            publisher
                .update(Input::default(), &mut missing_health)
                .unwrap(),
            None
        );
        assert_eq!(missing_health.diagnostics, vec![Event::HealthUnavailable]);
        assert!(missing_health.published.is_empty());
        assert!(missing_health.heartbeats.is_empty());

        // Missing CAN health also aborts cleanly.
        let mut missing_can = MockEffects::single(7, b"p0", Health::default());
        missing_can.can_health[0][2] = None;
        assert_eq!(
            publisher
                .update(Input::default(), &mut missing_can)
                .unwrap(),
            None
        );
        assert_eq!(
            missing_can.diagnostics.last(),
            Some(&Event::HealthUnavailable)
        );
        assert!(missing_can.published.is_empty());

        // Silent while ignited+onroad switches to NoOutput and disables power save.
        let mut fx = MockEffects::single(
            7,
            b"p1",
            Health {
                ignition_line: 1,
                safety_model: silent,
                power_save: 1,
                ..Health::default()
            },
        );
        assert_eq!(
            publisher
                .update(
                    Input {
                        onroad: true,
                        engaged: true,
                        spoofing_started: false,
                    },
                    &mut fx,
                )
                .unwrap(),
            Some(true)
        );
        assert_eq!(fx.safety_calls, vec![(0, no_output)]);
        assert_eq!(fx.power_save_calls, vec![(0, false)]);
        assert_eq!(fx.heartbeats, vec![(0, true)]);
        assert!(fx.published[0].1);

        // Offroad closes relay from HyundaiCanfd to NoOutput; unhealthy with ignition on does not exit.
        fx.safety_calls.clear();
        fx.power_save_calls.clear();
        fx.health[0].as_mut().unwrap().safety_model = hyundai;
        fx.health[0].as_mut().unwrap().power_save = 0;
        fx.healthy[0] = false;
        assert_eq!(
            publisher
                .update(
                    Input {
                        onroad: false,
                        engaged: false,
                        spoofing_started: false,
                    },
                    &mut fx,
                )
                .unwrap(),
            Some(true)
        );
        assert_eq!(fx.safety_calls, vec![(0, no_output)]);
        assert!(fx.power_save_calls.is_empty());
        assert!(!fx.published[1].1);
        assert!(!fx.exit_requested);
    }

    #[test]
    fn requests_exit_on_unhealthy_or_new_usb_panda_only_when_ignition_off() {
        let no_output = u16::from(SafetyModel::NoOutput) as u8;
        let mut publisher = Publisher::default();

        // Unhealthy while ignition off requests exit and emits UnhealthyReconnect.
        let mut unhealthy = MockEffects::single(
            7,
            b"known",
            Health {
                ignition_line: 0,
                safety_model: no_output,
                power_save: 1,
                ..Health::default()
            },
        );
        unhealthy.healthy[0] = false;
        assert_eq!(
            publisher
                .update(
                    Input {
                        onroad: true,
                        engaged: false,
                        spoofing_started: false,
                    },
                    &mut unhealthy,
                )
                .unwrap(),
            Some(false)
        );
        assert!(!unhealthy.published[0].1);
        assert!(unhealthy.exit_requested);
        assert!(unhealthy.diagnostics.contains(&Event::UnhealthyReconnect));
        assert_eq!(unhealthy.heartbeats, vec![(0, false)]);

        // New USB panda is ignored while onroad, but triggers exit when offroad + ignition off.
        let mut new_usb = MockEffects::single(
            7,
            b"known",
            Health {
                ignition_line: 0,
                safety_model: no_output,
                power_save: 1,
                ..Health::default()
            },
        );
        new_usb.usb_serials = vec![b"known".to_vec(), b"added".to_vec()];
        publisher
            .update(
                Input {
                    onroad: true,
                    engaged: false,
                    spoofing_started: false,
                },
                &mut new_usb,
            )
            .unwrap();
        assert!(!new_usb.exit_requested);

        publisher
            .update(
                Input {
                    onroad: false,
                    engaged: false,
                    spoofing_started: false,
                },
                &mut new_usb,
            )
            .unwrap();
        assert!(new_usb.exit_requested);
        assert!(new_usb
            .diagnostics
            .contains(&Event::NewPanda(b"added".to_vec())));
    }
}
