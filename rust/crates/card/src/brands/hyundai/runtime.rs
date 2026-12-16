use super::{
    bus::Fingerprints,
    config::CarConfig,
    controller::Controller,
    flags as f,
    state::{CanSetup, State},
    Error,
};
use capnp::message::{Builder, HeapAllocator};
use openpilot_can::Packet;
use openpilot_cereal::car_capnp::car_state;
use openpilot_params::Params;
use std::path::Path;

pub struct Setup<'a> {
    pub params_bytes: &'a [u8],
    pub dbc_root: &'a Path,
    pub settings: Params,
    pub fingerprints: &'a Fingerprints,
    pub now_ns: u64,
}

pub struct Hyundai {
    pub state: State,
    pub controller: Controller,
    pub spas: super::spas_signals::SpasSignals,
    spas_logged: (String, f64),
    pub kick: super::kick::Kick,
    kick_logged: &'static str,
    /// `ClassicCgwBlinker` (classic CAN only, opt-in test switch).
    pub cgw: super::cgw_kick::CgwKick,
    cgw_logged: (&'static str, u8),
    /// Recent matching EV4 SPAS2 city pre-signal `(send_ns, request)` (`card._city_signal_sent`).
    city_signal_sent: (u64, u64),
}

impl Hyundai {
    pub fn new(setup: Setup<'_>) -> Result<Self, Error> {
        let config = CarConfig::decode(setup.params_bytes, &setup.settings)?;
        let path = setup.dbc_root.join(if config.flags & f::CANFD != 0 {
            "hyundai_canfd_generated.dbc"
        } else {
            "hyundai_kia_generic.dbc"
        });
        let state = State::new(
            config,
            setup.settings,
            CanSetup {
                path: &path,
                fingerprints: setup.fingerprints,
                now_ns: setup.now_ns,
            },
        )?;
        let mut controller = Controller::new(&state)?;
        let spas = super::spas_signals::SpasSignals::new(
            state.config.flags & f::CANFD_SPAS_BLINKERS != 0,
            state.config.bus.ecan,
            &state.config.candidate,
        );
        let mut kick = super::kick::Kick::new(
            state.config.kick && state.config.flags & f::CANFD != 0,
            state.config.bus,
        );
        controller.kick_configured = kick.configured;
        kick.no_lever = state.config.kick_no_lever;
        if state.config.kick_alt_stalk {
            kick.stalk_address = super::spas::ALT_STALK;
        }
        kick.no_stock = state.config.kick_no_stock;
        let cgw = super::cgw_kick::CgwKick::new(
            state.config.classic_cgw && state.config.flags & f::CANFD == 0,
        );
        Ok(Self {
            state,
            controller,
            spas,
            spas_logged: (String::new(), 0.),
            kick,
            kick_logged: "idle",
            cgw,
            cgw_logged: ("idle", 0),
            city_signal_sent: (0, 0),
        })
    }

    pub fn update(
        &mut self,
        packets: &[Packet],
        now_ns: u64,
    ) -> Result<Builder<HeapAllocator>, Error> {
        if self.state.config.candidate == "KIA_EV4" {
            self.state.ev4_departure_plan = None;
        }
        let mut message = self.state.update(packets, now_ns)?;
        if self.state.config.candidate == "KIA_EV4" {
            let mut cs = message.get_root::<car_state::Builder<'_>>()?;
            if let Some(request) = city_signal_sent_request(
                self.city_signal_sent,
                now_ns,
                cs.reborrow_as_reader().get_can_valid(),
                self.controller.city_request(),
            ) {
                cs.set_city_signal_sent_request(request);
                self.state.commit(cs.into_reader())?;
            }
        }
        let now = now_ns as f64 * 1e-9;
        self.spas.observe(packets, now);
        if self.kick.configured {
            self.kick.refresh(&self.state.settings, now);
            self.kick
                .observe(packets, message.get_root::<car_state::Builder<'_>>()?, now);
        }
        if self.cgw.configured {
            self.cgw.refresh(&self.state.settings, now);
            self.cgw.observe(packets, now);
        }
        Ok(message)
    }
    pub fn apply(&mut self, input: super::ApplyInput<'_>) -> Result<super::ApplyOutput, Error> {
        let mut spas_sends = Vec::new();
        if self.spas.enabled {
            if let Some(subscribers) = input.subscribers {
                let now = input.now_ns as f64 * 1e-9;
                let cs = self
                    .state
                    .out
                    .get_root_as_reader::<car_state::Reader<'_>>()?;
                spas_sends = self.spas.update(super::spas_signals::Inputs {
                    cs,
                    subscribers,
                    settings: &self.state.settings,
                    now,
                    initialized: input.initialized,
                    controller_frame: u64::from(self.controller.frame),
                    writer: &mut self.controller.writer,
                    bus: self.state.config.bus,
                })?;
                // carrot card.py: CC.hudControl.physicalBlinkerHold = hold_value.
                self.controller.external_hold = self.spas.hold_value;
                self.log_spas(cs_blinkers(&self.state)?, now);
            }
        }
        if !self.spas.enabled {
            // controlsd's physical-hold.json lease (B1 path, carrot physical.py).
            self.controller.external_hold =
                input.control.get_hud_control()?.get_physical_blinker_hold();
        }
        let now = input.now_ns as f64 * 1e-9;
        if self.kick.configured {
            // carrot card.py `kick_valid`.
            let fresh = |name: &str| {
                input.subscribers.is_some_and(|subs| {
                    subs.topic(name).is_ok_and(|t| {
                        t.valid && t.alive && (0. ..0.2).contains(&(now - t.receive_time))
                    })
                })
            };
            let cs = self
                .state
                .out
                .get_root_as_reader::<car_state::Reader<'_>>()?;
            let valid = cs.get_can_valid()
                && !input.impact_reboot
                && input.model.is_some()
                && fresh("carControl")
                && fresh("modelV2");
            self.kick.update(valid, now);
            // carrot 5ab1b474d: the model lane phase only while the kick inputs
            // are valid.
            let lane = input
                .model
                .filter(|_| valid)
                .and_then(|model| {
                    use openpilot_cereal::log_capnp::{LaneChangeDirection, LaneChangeState};
                    let meta = model.get_meta().ok()?;
                    let phase = match meta.get_lane_change_state().ok()? {
                        LaneChangeState::Off => "off",
                        LaneChangeState::PreLaneChange => "preLaneChange",
                        LaneChangeState::LaneChangeStarting => "laneChangeStarting",
                        LaneChangeState::LaneChangeFinishing => "laneChangeFinishing",
                    };
                    let direction = match meta.get_lane_change_direction().ok()? {
                        LaneChangeDirection::Left => "left",
                        LaneChangeDirection::Right => "right",
                        LaneChangeDirection::None => "none",
                    };
                    Some(super::bluetooth_tap::LaneState { phase, direction })
                })
                .unwrap_or(super::bluetooth_tap::LaneState::UNKNOWN);
            let lateral_active = input.control.get_lat_active();
            match input.subscribers {
                Some(subs) => {
                    self.kick.request(
                        cs,
                        now,
                        input.initialized,
                        subs,
                        &self.state.settings,
                        lane,
                        lateral_active,
                    )?;
                }
                None => self.kick.direction = 0,
            }
            // The SPAS lease path owns APRK when it is on; an idle state
            // still gives the ECU back after the Kick was switched off.
            if self.kick.test_status != self.kick_logged {
                self.kick_logged = self.kick.test_status;
                self.state.inputs.diagnostics.logs.push(crate::core::VehicleLog {
                    level: crate::query::DiagnosticLevel::Info,
                    message: format!(
                        "hyundai_kick_test status={} direction={} output_ready={} no_lever={}",
                        self.kick.test_status,
                        self.kick.direction,
                        self.kick.output_ready,
                        self.kick.no_lever
                    ),
                });
            }
            if self.state.config.flags & f::CANFD_SPAS_BLINKERS == 0 && self.kick.aprk_running() {
                spas_sends.extend(self.kick.aprk_blinkers(
                    &mut self.controller.writer,
                    cs,
                    self.controller.frame,
                )?);
            }
        }
        if self.cgw.configured {
            let fresh = |name: &str| {
                input.subscribers.is_some_and(|subs| {
                    subs.topic(name).is_ok_and(|t| {
                        t.valid && t.alive && (0. ..0.2).contains(&(now - t.receive_time))
                    })
                })
            };
            let cs = self
                .state
                .out
                .get_root_as_reader::<car_state::Reader<'_>>()?;
            let valid = cs.get_can_valid()
                && !input.impact_reboot
                && input.model.is_some()
                && fresh("carControl")
                && fresh("modelV2");
            self.cgw.update(valid, now);
            match input.subscribers {
                Some(subs) => {
                    self.cgw
                        .request(cs, now, input.initialized, subs, &self.state.settings)?;
                }
                None => self.cgw.direction = 0,
            }
        }
        let engaged = input.control.get_enabled();
        let lat_active = input.control.get_lat_active();
        let send_ns = input.monotonic_ns;
        if self.state.config.candidate == "KIA_EV4" {
            if let Some(subscribers) = input.subscribers {
                let cs = self
                    .state
                    .out
                    .get_root_as_reader::<car_state::Reader<'_>>()?;
                let sub_now = input.monotonic_ns as f64 * 1e-9;
                self.state.ev4_departure_plan =
                    if cs.get_standstill() && input.control.get_long_active() {
                        super::ev4_lead_restart::restart_plan(subscribers, sub_now)
                    } else {
                        None
                    };
            }
        }
        let isolation_mask = input
            .model
            .and_then(|model| model.get_meta().ok())
            .map(|meta| meta.get_indicator_isolation_mask());
        let mut output = self.controller.apply(&mut self.state, input)?;
        if !spas_sends.is_empty() {
            spas_sends.append(&mut output.can);
            output.can = spas_sends;
        }
        if self.kick.configured {
            output.can = self
                .kick
                .isolate(std::mem::take(&mut output.can), isolation_mask, now);
            let cs = self
                .state
                .out
                .get_root_as_reader::<car_state::Reader<'_>>()?;
            self.kick.feedback(cs, now, &output.can);
        }
        if self.cgw.configured {
            let cs = self
                .state
                .out
                .get_root_as_reader::<car_state::Reader<'_>>()?;
            let frames = self
                .cgw
                .frames(cs, engaged, isolation_mask, now, &self.state.settings);
            self.cgw.feedback(now, &frames);
            output.can.extend(frames);
            self.log_cgw();
        }
        let request = self.controller.city_request();
        if request != 0 && lat_active {
            let cs = self
                .state
                .out
                .get_root_as_reader::<car_state::Reader<'_>>()?;
            if cs.get_can_valid()
                && matching_city_spas2_sent(
                    &output.can,
                    self.state.config.bus.ecan,
                    self.controller.blinker_side(),
                )
            {
                self.city_signal_sent = (send_ns, request);
            }
        }
        Ok(output)
    }
    /// One line per status or side change, so a drive or parked test can be
    /// read back from the rlog.
    fn log_cgw(&mut self) {
        let c = &self.cgw;
        if (c.status, c.direction) != self.cgw_logged {
            self.state
                .inputs
                .diagnostics
                .logs
                .push(crate::core::VehicleLog {
                    level: crate::query::DiagnosticLevel::Info,
                    message: format!(
                        "hyundai_classic_cgw status={} direction={} sent={} test={} lamp_sent={}",
                        c.status, c.direction, c.sent, c.test_value, c.lamp_sent
                    ),
                });
            self.cgw_logged = (c.status, c.direction);
        }
    }
    /// carrot card.py `cloudlog.event('hyundai_spas', ...)`: on every status
    /// change, and once a second while a session or a parked trial runs.
    fn log_spas(&mut self, blinkers: (bool, bool), now: f64) {
        let s = &self.spas;
        let running = s.session.state != super::spas::State::Idle
            || (s.test_direct && s.test_request.is_some());
        if s.status != self.spas_logged.0 || (running && now >= self.spas_logged.1) {
            self.state.inputs.diagnostics.logs.push(crate::core::VehicleLog {
                level: crate::query::DiagnosticLevel::Info,
                message: format!(
                    "hyundai_spas state={} reason={} request={:?} direction={:?} left={} right={} hold={} trial={} trial_status={} restored_ack={} stock_resumed={}",
                    s.session.state.name(),
                    s.session.reason,
                    s.session.request(),
                    s.session.direction(),
                    blinkers.0,
                    blinkers.1,
                    s.hold_value,
                    s.test_setting,
                    s.status,
                    s.session.restore_ack,
                    s.session.stock_resumed,
                ),
            });
            self.spas_logged = (s.status.clone(), now + 1.);
        }
    }
    pub fn init(&mut self, io: &mut impl crate::firmware_query::StartupIo) -> Result<(), Error> {
        super::startup::init(&mut self.state, io)
    }
    pub fn deinit(&mut self, _io: &mut impl crate::firmware_query::StartupIo) -> Result<(), Error> {
        Ok(())
    }
    pub fn set_soft_hold(&mut self, active: i16) {
        self.state.soft_hold = active;
    }
    pub fn commit_state(&mut self, state: car_state::Reader<'_>) -> Result<(), Error> {
        self.state.commit(state)
    }
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        let mut lines = std::mem::take(&mut self.state.inputs.diagnostics.prints);
        lines.append(&mut self.controller.buttons.diagnostics);
        lines
    }
    pub fn take_logs(&mut self) -> Vec<crate::core::VehicleLog> {
        let mut logs = std::mem::take(&mut self.state.inputs.diagnostics.logs);
        logs.append(&mut self.controller.steering.logs);
        logs
    }
    pub fn take_warnings(&mut self) -> Vec<String> {
        let mut warnings = std::mem::take(&mut self.state.inputs.diagnostics.warnings);
        if let Some(stopping) = &mut self.controller.stopping {
            warnings.append(&mut stopping.warnings);
        }
        warnings
    }
}

fn cs_blinkers(state: &State) -> Result<(bool, bool), Error> {
    let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
    Ok((cs.get_left_blinker(), cs.get_right_blinker()))
}

const CITY_SIGNAL_SENT_MAX_AGE_NS: u64 = 150_000_000;

fn matching_city_spas2_sent(frames: &[openpilot_can::Frame], ecan: u8, blinker_side: u8) -> bool {
    frames.iter().any(|frame| {
        frame.address == 0x16A
            && frame.bus == ecan
            && frame.data.len() == 32
            && (frame.data[16] >> 5) == blinker_side
    })
}

fn city_signal_sent_request(
    sent: (u64, u64),
    now_ns: u64,
    can_valid: bool,
    current_request: u64,
) -> Option<u64> {
    let (stamp, request) = sent;
    (request != 0
        && can_valid
        && now_ns >= stamp
        && now_ns - stamp < CITY_SIGNAL_SENT_MAX_AGE_NS
        && request == current_request)
        .then_some(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_can::Frame;

    #[test]
    fn city_signal_sent_matches_final_spas2_packet_and_freshness_window() {
        let mut data = vec![0u8; 32];
        data[16] = 4 << 5; // right blinker (side = 4)
        let frame = Frame {
            address: 0x16A,
            bus: 0,
            data,
        };
        assert!(matching_city_spas2_sent(&[frame.clone()], 0, 4));
        assert!(!matching_city_spas2_sent(&[frame.clone()], 0, 3));
        assert!(!matching_city_spas2_sent(&[frame.clone()], 1, 4));
        let mut short = frame;
        short.data.pop();
        assert!(!matching_city_spas2_sent(&[short], 0, 4));

        let sent = (1_000_000_000_u64, 42_u64);
        assert_eq!(
            city_signal_sent_request(sent, 1_149_999_999, true, 42),
            Some(42)
        );
        assert_eq!(
            city_signal_sent_request(sent, 1_150_000_000, true, 42),
            None
        );
        assert_eq!(city_signal_sent_request(sent, 999_999_999, true, 42), None);
        assert_eq!(
            city_signal_sent_request(sent, 1_010_000_000, false, 42),
            None
        );
        assert_eq!(
            city_signal_sent_request(sent, 1_010_000_000, true, 99),
            None
        );
        assert_eq!(
            city_signal_sent_request((1_000_000_000, 0), 1_010_000_000, true, 0),
            None
        );
    }
}
