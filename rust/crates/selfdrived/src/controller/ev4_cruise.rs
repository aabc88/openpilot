//! EV4 ALT2: a remote or pedal request cannot itself grant cruise authority.
use super::{config::Config, views::Views, Error};
use crate::car_specific::{ButtonType, CarState, GearShifter};
use openpilot_cereal::{
    car_capnp::car_params::SafetyModel,
    log_capnp::{
        onroad_event::EventName as E,
        panda_state::{FaultStatus, FaultType as Fault},
    },
};
use openpilot_messaging::state::State;

// Same model-specific wire bit as card::brands::hyundai::flags::safety.
const CANFD_EV4_ALT2: u16 = 8192;

pub(super) struct Ev4CruiseGate {
    index: usize,
    parameter: u16,
    experience: i16,
    last_inhibit: f64,
    pressed: Option<ButtonType>,
}

impl Ev4CruiseGate {
    pub(super) fn new(config: &Config) -> Option<Self> {
        let (index, cfg) = config.safety.iter().enumerate().find(|(_, cfg)| {
            cfg.model == SafetyModel::HyundaiCanfd && cfg.parameter & CANFD_EV4_ALT2 != 0
        })?;
        Some(Self {
            index,
            parameter: cfg.parameter,
            experience: config.alternative_experience,
            last_inhibit: 0.,
            pressed: None,
        })
    }

    pub(super) fn invalidate(&mut self, car_time: f64) {
        self.last_inhibit = car_time;
        self.pressed = None;
    }

    pub(super) fn filter_events(
        &mut self,
        events: &mut Vec<E>,
        cs: &CarState,
        regen_braking: bool,
        state: &State,
        car_time: f64,
        now: f64,
    ) -> Result<(), Error> {
        let inhibit = cs.gear_shifter != GearShifter::Drive
            || cs.brake_pressed
            || (cs.gas_pressed && self.experience & 1 == 0)
            || regen_braking
            || cs.activate_cruise < 0
            || cs.button_events.len() > 1
            || cs
                .button_events
                .iter()
                .any(|b| matches!(b.kind, ButtonType::Cancel | ButtonType::MainCruise));
        // A release+press in one sample is a switch without neutral.
        // Discard both the old press and the new, unarmed one.
        let mut manual = false;
        if inhibit {
            self.invalidate(car_time);
        } else if let Some(button) = cs.button_events.first() {
            manual = cs.button_enable && !button.pressed && self.pressed == Some(button.kind);
            self.pressed = (button.pressed
                && matches!(
                    button.kind,
                    ButtonType::AccelCruise | ButtonType::DecelCruise
                ))
            .then_some(button.kind);
        }
        if !events.contains(&E::ButtonEnable) {
            return Ok(());
        }
        if inhibit || (cs.button_enable && !manual) || !self.authorized(state, now, manual)? {
            // Keep the original CS as history so a later grant cannot replay this edge.
            events.retain(|e| *e != E::ButtonEnable);
        }
        Ok(())
    }

    fn authorized(&self, state: &State, now: f64, manual: bool) -> Result<bool, Error> {
        let stamp = state.topic("pandaStates")?.log_mono_time as f64 * 1e-9;
        if stamp <= 0.
            || !(0. ..=0.2).contains(&(now - stamp))
            || !state.all_checks(&["pandaStates"])?
        {
            return Ok(false);
        }
        let Some(panda) = (Views { state }).pandas()?.iter().nth(self.index) else {
            return Ok(false);
        };
        // CAN rate flags can outlive the fault. Check current bus state and
        // leave sustained-fault detection to the existing VehicleFaultMonitor.
        if panda.get_fault_status()? == FaultStatus::FaultPerm
            || panda.get_faults()?.iter().any(|f| {
                !matches!(
                    f,
                    Ok(Fault::InterruptRateCan1
                        | Fault::InterruptRateCan2
                        | Fault::InterruptRateCan3)
                )
            })
            || [
                panda.get_can_state0()?,
                panda.get_can_state1()?,
                panda.get_can_state2()?,
            ]
            .iter()
            .any(|bus| bus.get_bus_off() || bus.get_error_passive())
        {
            return Ok(false);
        }
        // The 10 Hz grant may lag a physical release. Always verify identity and health.
        let granted = manual || (stamp > self.last_inhibit && panda.get_controls_allowed());
        Ok(granted
            && panda.get_safety_model()? == SafetyModel::HyundaiCanfd
            && panda.get_safety_param() == self.parameter
            && panda.get_alternative_experience() == self.experience
            && !panda.get_safety_rx_checks_invalid()
            && !panda.get_heartbeat_lost())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{car_specific::Button, controller::car_frame::CarFrame};
    use openpilot_cereal::{car_capnp::car_params, log_capnp::event};
    use openpilot_messaging::state::Options;

    const PARAM: u16 = 189 | CANFD_EV4_ALT2;

    fn gate(model: SafetyModel, param: u16) -> Option<Ev4CruiseGate> {
        let mut cp = capnp::message::Builder::new_default();
        let mut params = cp.init_root::<car_params::Builder>();
        params.set_alternative_experience(1);
        let mut config = params.init_safety_configs(1).get(0);
        config.set_safety_model(model);
        config.set_safety_param(param);
        Ev4CruiseGate::new(&Config::read(cp.get_root_as_reader().unwrap()).unwrap())
    }

    fn status(param: u16, allowed: bool, stamp: u64) -> State {
        status_with_bus(param, allowed, stamp, None)
    }

    fn status_with_bus(param: u16, allowed: bool, stamp: u64, passive: Option<bool>) -> State {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time(stamp);
        let mut panda = root.init_panda_states(1).get(0);
        panda.set_safety_model(SafetyModel::HyundaiCanfd);
        panda.set_safety_param(param);
        panda.set_alternative_experience(1);
        panda.set_controls_allowed(allowed);
        if let Some(passive) = passive {
            panda.set_fault_status(FaultStatus::FaultTemp);
            panda
                .reborrow()
                .init_faults(1)
                .set(0, Fault::InterruptRateCan1);
            panda
                .reborrow()
                .init_can_state0()
                .set_error_passive(passive);
        }
        let mut state = State::new(
            &["pandaStates"],
            Options {
                ignore_frequency: vec!["pandaStates".into()],
                ..Options::default()
            },
        )
        .unwrap();
        state
            .update(1.1, &[capnp::serialize::write_message_to_words(&msg)])
            .unwrap();
        state
    }

    #[test]
    fn ev4_latched_rate_flag_does_not_mask_live_errors() {
        let gate = gate(SafetyModel::HyundaiCanfd, PARAM).unwrap();
        for passive in [false, true] {
            let status = status_with_bus(PARAM, false, 1_000_000_000, Some(passive));
            assert_eq!(gate.authorized(&status, 1.1, true).unwrap(), !passive);
        }
    }

    #[test]
    fn ev4_automatic_enable_needs_a_post_brake_grant_and_keeps_disables() {
        assert!(gate(SafetyModel::Hyundai, PARAM).is_none());
        assert!(gate(SafetyModel::HyundaiCanfd, 189).is_none());
        let mut gate = gate(SafetyModel::HyundaiCanfd, PARAM).unwrap();
        let mut cs = CarState::read(CarFrame::initial().unwrap().state().unwrap()).unwrap();
        cs.gear_shifter = GearShifter::Drive;
        let valid = status(PARAM, true, 1_000_000_000);
        assert!(gate.authorized(&valid, 1.1, false).unwrap());
        assert!(!gate.authorized(&valid, 1.21, false).unwrap());
        assert!(!gate.authorized(&valid, 0.99, false).unwrap());
        assert!(!gate
            .authorized(&status(189, true, 1_000_000_000), 1.1, false)
            .unwrap());
        gate.pressed = Some(ButtonType::AccelCruise);
        gate.invalidate(1.01);
        assert!(gate.pressed.is_none());
        assert!(!gate.authorized(&valid, 1.1, false).unwrap());
        assert!(!gate
            .authorized(&status(189, false, 1_050_000_000), 1.1, true)
            .unwrap());
        cs.brake_pressed = true;
        gate.filter_events(&mut vec![], &cs, false, &valid, 1.02, 1.02)
            .unwrap();
        cs.brake_pressed = false;
        cs.activate_cruise = 1;
        let mut events = vec![
            E::ButtonEnable,
            E::ButtonCancel,
            E::PedalPressed,
            E::ControlsMismatch,
        ];
        gate.filter_events(&mut events, &cs, false, &valid, 1.1, 1.1)
            .unwrap();
        assert_eq!(
            events,
            [E::ButtonCancel, E::PedalPressed, E::ControlsMismatch]
        );
        assert_eq!(cs.activate_cruise, 1);
        assert!(gate
            .authorized(&status(PARAM, true, 1_050_000_000), 1.1, false)
            .unwrap());
    }

    #[test]
    fn ev4_only_physical_res_set_releases_can_precede_panda_status() {
        let mut gate = gate(SafetyModel::HyundaiCanfd, PARAM).unwrap();
        let mut cs = CarState::read(CarFrame::initial().unwrap().state().unwrap()).unwrap();
        cs.gear_shifter = GearShifter::Drive;
        let denied = status(PARAM, false, 1_000_000_000);
        for (kind, pressed, enabled, allowed) in [
            (ButtonType::AccelCruise, false, true, true),
            (ButtonType::DecelCruise, false, true, true),
            (ButtonType::AccelCruise, true, true, false),
            (ButtonType::DecelCruise, false, false, false),
            (ButtonType::GapAdjustCruise, false, true, false),
        ] {
            cs.button_enable = false;
            cs.button_events = vec![Button {
                kind,
                pressed: true,
            }];
            gate.filter_events(&mut vec![], &cs, false, &denied, 1.01, 1.01)
                .unwrap();
            cs.button_events = vec![Button { kind, pressed }];
            cs.button_enable = enabled;
            let mut events = vec![E::ButtonEnable];
            gate.filter_events(&mut events, &cs, false, &denied, 1.1, 1.1)
                .unwrap();
            assert_eq!(events.contains(&E::ButtonEnable), allowed);
        }
        cs.button_events = vec![Button {
            kind: ButtonType::AccelCruise,
            pressed: false,
        }];
        for (gear, brake, regen, gas, experience, allowed) in [
            (GearShifter::Reverse, false, false, false, 1, false),
            (GearShifter::Drive, true, false, false, 1, false),
            (GearShifter::Drive, false, true, false, 1, false),
            (GearShifter::Drive, false, false, true, 0, false),
            (GearShifter::Drive, false, false, true, 1, true),
        ] {
            gate.pressed = Some(ButtonType::AccelCruise);
            gate.experience = experience;
            cs.gear_shifter = gear;
            cs.brake_pressed = brake;
            cs.gas_pressed = gas;
            let mut events = vec![E::ButtonEnable];
            gate.filter_events(&mut events, &cs, regen, &denied, 1.1, 1.1)
                .unwrap();
            assert_eq!(events.contains(&E::ButtonEnable), allowed);
        }
    }
}
