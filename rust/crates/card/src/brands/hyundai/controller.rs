use super::{
    controller_buttons::Buttons,
    controller_control::Steering,
    controller_model::Model,
    controller_settings::Settings,
    flags as f,
    jerk::{CruiseInput, HyundaiJerk, JerkInput},
    lead::LeadLateralFilter,
    limits::TorqueLimits,
    state::State,
    state_fields::float32,
    stopping::CanfdStopping,
    wire::{CanWriter, Values},
    Error,
};
use crate::core::{ApplyInput, ApplyOutput};
use capnp::message::Builder;
use openpilot_can::Frame;
use openpilot_cereal::car_capnp::{car_control, car_state};
use std::collections::BTreeMap;

pub struct Controller {
    lane_reader: openpilot_ssikssik::lane_input::LaneReader,
    lane_enabled: bool,
    pub frame: u32,
    pub writer: CanWriter,
    /// carrot `hudControl.physicalBlinkerHold`: 0 none, 1 release, 2 left, 3 right.
    pub external_hold: u8,
    pub settings: Settings,
    pub steering: Steering,
    pub buttons: Buttons,
    pub jerk: HyundaiJerk,
    pub lateral: LeadLateralFilter,
    pub blink_hold: super::blink_hold::BlinkHold,
    /// carrot `create_ccnc_messages` state (PR580: camera sync, CCNC display).
    pub cluster: super::canfd_cluster::ClusterState,
    /// CcncClusterDisplay / CcncTrafficBackground, read every second.
    pub ccnc_keys: (bool, bool),
    /// CcncFrontRadarSide, read every second.
    pub front_radar_side: u8,
    pub stopping: Option<CanfdStopping>,
    pub ev4_lead_restart: Option<super::ev4_lead_restart::Ev4LeadRestart>,
    /// Frame of the last standstill; None until one is seen (no departure boost right after start-up).
    pub standstill_frame: Option<u32>,
    pub accel_last: f64,
    pub value_last: f64,
    pub lkas_active: bool,
    pub lane_check: i32,
    pub steering_template_ready: bool,
    /// True when the carrot-wip KickOutput lease (`safetyParam & 32768`) owns CAN-FD SPAS.
    pub kick_configured: bool,
    pub aprk: super::aprk_blinkers::AprkBlinkers,
    pub ev4_park_dtc: super::aprk_blinkers::Ev4ParkDtcClear,
    /// Comma Pedal command source on configured cars (carrot `PedalInterceptor`).
    pub pedal: Option<super::pedal::Interceptor>,
}

impl Controller {
    pub fn new(state: &State) -> Result<Self, Error> {
        Ok(Self {
            lane_reader: Default::default(),
            lane_enabled: false,
            frame: 0,
            external_hold: 0,
            writer: CanWriter::from_dbc(std::sync::Arc::clone(&state.inputs.pt.dbc)),
            pedal: super::pedal::configured(&state.config.candidate, state.config.flags)
                .zip(state.inputs.pedal.as_ref())
                .map(|(profile, parser)| {
                    super::pedal::Interceptor::new(std::sync::Arc::clone(&parser.dbc), profile)
                }),
            settings: Settings::new(
                TorqueLimits::new(&state.config.candidate, state.config.flags),
                &state.settings,
            )?,
            steering: Steering::default(),
            buttons: Buttons::default(),
            jerk: HyundaiJerk::default(),
            lateral: LeadLateralFilter::default(),
            blink_hold: super::blink_hold::BlinkHold::default(),
            cluster: super::canfd_cluster::ClusterState::default(),
            ccnc_keys: (false, false),
            front_radar_side: 0,
            stopping: if state.config.flags & f::CANFD != 0 && state.config.longitudinal {
                Some(CanfdStopping::default())
            } else {
                None
            },
            ev4_lead_restart: None,
            standstill_frame: None,
            accel_last: 0.,
            value_last: 0.,
            lkas_active: false,
            lane_check: 0,
            steering_template_ready: false,
            kick_configured: false,
            aprk: super::aprk_blinkers::AprkBlinkers::default(),
            ev4_park_dtc: super::aprk_blinkers::Ev4ParkDtcClear::new(
                &state.config.candidate,
                state.config.flags,
            ),
        })
    }

    pub fn city_request(&self) -> u64 {
        self.aprk.city_request()
    }

    pub fn blinker_side(&self) -> u8 {
        self.aprk.blinker_side()
    }

    pub fn remote_blinker(&self) -> u8 {
        self.aprk.remote_blinker()
    }

    pub fn set_remote_blinker(&mut self, value: u8) {
        self.aprk.set_remote_blinker(value);
    }

    pub fn jerk(
        &mut self,
        input: (car_control::Reader<'_>, &State),
        command: &super::controller_control::Command,
    ) -> Result<(), Error> {
        let (cc, state) = input;
        let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
        let actuator = cc.get_actuators()?;
        let hud = cc.get_hud_control()?;
        self.jerk.make(JerkInput {
            canfd: state.config.flags & f::CANFD != 0,
            state: actuator.get_long_control_state()?,
            accel: command.accel,
            measured_accel: f64::from(cs.get_a_ego()),
            actuator_jerk: f64::from(actuator.get_jerk()),
            brake: cs.get_brake_pressed(),
            gas: cs.get_gas_pressed(),
        })?;
        if cs.get_standstill() {
            self.standstill_frame = Some(self.frame);
        }
        if state.config.flags & f::CANFD != 0
            && self.settings.stop_go_assist >= 2
            && self.settings.stop_go_start_strength > 0
            && command.accel > 0.
            && f64::from(cs.get_v_ego()) < 3.
            && self
                .standstill_frame
                .is_some_and(|frame| f64::from(self.frame.saturating_sub(frame)) * 0.01 < 3.)
        {
            let depart_jerk =
                1.0 + 0.4 * f64::from(self.settings.stop_go_start_strength.clamp(1, 10));
            self.jerk.jerk_u = self.jerk.jerk_u.max(depart_jerk);
        }
        self.jerk.check_cruise(CruiseInput {
            decel: super::settings_float::read(&state.settings, "CarrotCruiseDecel")?,
            atc_decel: super::settings_float::read(&state.settings, "CarrotCruiseAtcDecel")?,
            atc_distance: f64::from(hud.get_atc_distance()),
            carrot_cruise: i32::from(cs.get_carrot_cruise()),
            override_active: cc.get_cruise_control()?.get_override(),
            long_active: cc.get_long_active(),
            parallax_active: actuator.get_parallax_active(),
            soft_hold: state.soft_hold != 0,
            stopping: command.stopping,
            speed: f64::from(cs.get_v_ego()),
            target_accel: f64::from(actuator.get_a_target()),
            accel: command.accel,
            measured_accel: f64::from(cs.get_a_ego()),
        });
        Ok(())
    }

    pub fn apply(
        &mut self,
        state: &mut State,
        input: ApplyInput<'_>,
    ) -> Result<ApplyOutput, Error> {
        let mut suppress_lat = false;
        if !self.steering_template_ready
            && state.config.flags & f::CANFD != 0
            && state.config.flags & f::CAMERA_SCC != 0
        {
            let key = if state.config.flags & f::ANGLE_CONTROL != 0 {
                "lfa_alt"
            } else {
                "lfa"
            };
            self.steering_template_ready = state.inputs.captured(key)?.is_some();
            if !self.steering_template_ready && input.control.get_lat_active() {
                suppress_lat = true;
            }
        }
        if !suppress_lat
            && input.control.get_lat_active()
            && state.config.candidate == "HYUNDAI_IONIQ_5_PE"
            && park_assist_active(state)?
        {
            suppress_lat = true;
        }
        let mut guarded_control = Builder::new_default();
        let cc = if suppress_lat {
            guarded_control.set_root(input.control)?;
            guarded_control
                .get_root::<car_control::Builder<'_>>()?
                .set_lat_active(false);
            guarded_control.get_root_as_reader::<car_control::Reader<'_>>()?
        } else {
            input.control
        };
        if self.frame.is_multiple_of(50) {
            self.settings.refresh(&state.settings)?;
        }
        if self.frame % 50 == 25 || self.frame == 0 {
            if let Some(stopping) = &mut self.stopping {
                let stop_go_assist =
                    super::parameters::setting_int(&state.settings, "StopGoLongAssist")?;
                stopping.unheld_brake = stop_go_assist >= 1;
                stopping.final_taper = state.settings.get_bool("SmoothFinalStop")?;
                if state.config.candidate == "KIA_EV4" && state.config.flags & f::CAMERA_SCC != 0 {
                    let lead_accel_response =
                        super::parameters::setting_int(&state.settings, "LeadAccelResponse")?;
                    if stop_go_assist < 2 && lead_accel_response >= 3 {
                        self.ev4_lead_restart
                            .get_or_insert_with(super::ev4_lead_restart::Ev4LeadRestart::default);
                    } else {
                        self.ev4_lead_restart = None;
                    }
                }
            }
        }
        if state.config.flags & f::CANFD != 0 {
            self.aprk
                .refresh(self.frame, &state.config.candidate, &state.settings)?;
        }
        if let Some(stopping) = &mut self.stopping {
            stopping.smooth_lead = matches!(
                state.config.candidate.as_str(),
                "KIA_EV4" | "KIA_K8_HEV_1ST_GEN"
            ) && cc.get_actuators()?.get_smooth_lead_stop();
        }
        self.settings
            .lane_change(cc.get_hud_control()?.get_model_desire());
        self.settings
            .limits
            .apply_classic_limits(state.config.flags);
        let mut model = Model::read(input.model, input.radar)?;
        if self.frame.is_multiple_of(100) {
            self.lane_enabled =
                openpilot_ssikssik::peripherals::hda1_ccnc("hyundai", state.config.flags)
                    && openpilot_ssikssik::peripherals::lane_rate(&state.settings)? > 0;
            if !self.lane_enabled {
                self.cluster.display.clear_paint();
                self.lane_reader = Default::default();
            }
        }
        if self.lane_enabled {
            model.markings = Some(
                input
                    .subscribers
                    .map(|bus| self.lane_reader.read(bus, input.monotonic_ns))
                    .unwrap_or_default(),
            );
        }
        model.nav = input.subscribers.and_then(|subscribers| {
            super::cluster_extras::NavLimit::read(
                subscribers,
                num_traits::ToPrimitive::to_f64(&input.now_ns).unwrap_or(0.) * 1e-9,
            )
        });
        let mut command = self.steering.update(
            (cc, state, &model, input.now_ns),
            &self.settings,
            self.frame,
        )?;
        let captures: BTreeMap<&str, Values> = state
            .inputs
            .captures
            .keys()
            .map(|key| {
                Ok((
                    *key,
                    state
                        .inputs
                        .captured(key)?
                        .ok_or_else(|| Error::Signal((*key).into()))?,
                ))
            })
            .collect::<Result<_, Error>>()?;
        let mut can = Vec::new();
        if self.frame.is_multiple_of(100)
            && state.config.flags & f::CAMERA_SCC == 0
            && state.config.longitudinal
            && self.pedal.is_none()
        {
            let (address, bus) = if state.config.flags & f::HDA2 != 0 {
                (0x730, state.config.bus.ecan)
            } else {
                (
                    0x7d0,
                    if state.config.flags & f::CANFD != 0 {
                        state.config.bus.ecan
                    } else {
                        0
                    },
                )
            };
            can.push(Frame {
                address,
                bus,
                data: vec![2, 0x3e, 0x80, 0, 0, 0, 0, 0],
            });
            if state.config.flags & f::ENABLE_BLINKERS != 0 {
                can.push(Frame {
                    address: 0x7b1,
                    bus: state.config.bus.ecan,
                    data: vec![2, 0x3e, 0x80, 0, 0, 0, 0, 0],
                });
            }
        }
        if state.config.flags & f::CANFD != 0 {
            let spas_owns_steering = {
                let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
                let mdps_spas_mode = state
                    .inputs
                    .pt
                    .raw
                    .get(&0xEA)
                    .and_then(|raw| raw.get(5))
                    .map(|&byte| byte & 0x07);
                self.aprk.update_spas_assist(
                    self.frame,
                    state.config.flags,
                    cc,
                    cs,
                    mdps_spas_mode,
                )?
            };
            if spas_owns_steering {
                command.request = false;
                command.authority = 0.;
            }
            if cc.get_enabled() && self.frame.is_multiple_of(2) {
                state.stock_adopt.engaged();
            }
            can.extend(super::controller_fd::messages(
                self,
                (cc, state, input.model, input.radar, input.now_ns),
                (&command, &model, &captures, spas_owns_steering),
            )?);
            let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
            can.extend(
                self.ev4_park_dtc
                    .update(self.frame, state.config.bus, cc, cs)?,
            );
        } else {
            can.extend(super::controller_legacy::messages(
                self,
                (cc, state),
                (&command, &captures),
            )?);
        }
        let mut actuators = Builder::new_default();
        actuators.set_root(cc.get_actuators()?)?;
        let mut output = actuators.get_root::<car_control::actuators::Builder<'_>>()?;
        output.set_torque(float32(command.torque / self.settings.limits.max)?);
        output.set_torque_output_can(float32(if state.config.flags & f::ANGLE_CONTROL != 0 {
            command.authority
        } else {
            command.torque
        })?);
        let [angle, acceleration] = super::limits::actuator_values(command.angle, command.accel)?;
        output.set_steering_angle_deg(angle);
        output.set_stop_object_active(
            self.stopping
                .as_ref()
                .is_some_and(|stopping| stopping.stop_object_active),
        );
        output.set_accel(acceleration);
        self.frame += 1;
        Ok(ApplyOutput { actuators, can })
    }
}

const PARK_ASSIST_VALUE63: f64 = 15.;
const PARK_ASSIST_MAX_KPH: f64 = 10.;

/// Stock parking assist steering (`LFA.VALUE63 == 15` below 10 km/h): stand
/// aside on verified yield cars (`HYUNDAI_IONIQ_5_PE`).
pub(super) fn park_assist_active(state: &State) -> Result<bool, Error> {
    let Some(lfa) = state.inputs.captured("lfa")? else {
        return Ok(false);
    };
    let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
    Ok(lfa_park_assist_active(&lfa, f64::from(cs.get_v_ego_raw())))
}

fn lfa_park_assist_active(lfa: &Values, v_ego_raw: f64) -> bool {
    lfa.get("VALUE63").copied().unwrap_or(0.) == PARK_ASSIST_VALUE63
        && v_ego_raw * 3.6 < PARK_ASSIST_MAX_KPH
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::wire::values;

    #[test]
    fn park_assist_active_matches_value63_and_speed_limit() {
        let active = values(&[("VALUE63", 15.)]);
        let inactive = values(&[("VALUE63", 14.)]);
        assert!(lfa_park_assist_active(&active, 9.9 / 3.6));
        assert!(!lfa_park_assist_active(&active, 10.0 / 3.6));
        assert!(!lfa_park_assist_active(&inactive, 0.0));
        assert!(!lfa_park_assist_active(&Values::new(), 0.0));
    }
}
