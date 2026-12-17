use super::{
    canfd_buttons,
    controller_settings::Settings,
    flags as f, legacy_steering,
    state::State,
    wire::{CanWriter, Values},
    Error,
};
use num_traits::ToPrimitive;
use openpilot_can::Frame;
use openpilot_cereal::car_capnp::{car_control, car_state};
use std::collections::BTreeMap;

pub struct Buttons {
    pub diagnostics: Vec<String>,
    last_frame: i64,
    activation: u8,
    wait: i32,
    count: i32,
    previous_speed: f64,
    alternate_count: u32,
    alternate_values: Option<Values>,
    pub main_trigger: i32,
    pub lfa_trigger: i32,
}

impl Default for Buttons {
    fn default() -> Self {
        Self {
            diagnostics: Vec::new(),
            last_frame: 0,
            activation: 0,
            wait: 12,
            count: 0,
            previous_speed: 0.,
            alternate_count: 0,
            alternate_values: None,
            main_trigger: 0,
            lfa_trigger: 0,
        }
    }
}

impl Buttons {
    pub fn toggle(&mut self, cc: car_control::Reader<'_>, state: &State) -> Result<(), Error> {
        self.main_trigger = (self.main_trigger - 1).max(-200);
        self.lfa_trigger = (self.lfa_trigger - 1).max(-200);
        let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
        if cs.get_brake_hold_active() || cs.get_parking_brake() {
            self.main_trigger = -200;
            return Ok(());
        }
        if self.main_trigger == -200 && self.lfa_trigger == -200 {
            if cc.get_enabled() && !state.main_mode && cs.get_v_ego() > 3. {
                self.main_trigger = 6;
            } else if cc.get_lat_active() && state.lfa_icon == 0. {
                self.lfa_trigger = 6;
            }
        }
        Ok(())
    }

    pub fn spam(
        &mut self,
        input: (car_control::Reader<'_>, &State),
        settings: &Settings,
        frame: u32,
    ) -> Result<u8, Error> {
        let (cc, state) = input;
        let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
        if cs.get_brake_pressed() || cs.get_brake_hold_active() || cs.get_parking_brake() {
            self.activation = 0;
            return Ok(0);
        }
        let hud = cc.get_hud_control()?;
        let cruise = cs.get_cruise_state()?;
        let resume = cc.get_cruise_control()?.get_resume();
        let unit = if state.metric { 3.6 } else { 1. / 0.44704 };
        let target = (f64::from(hud.get_set_speed()) * unit + 0.5).trunc();
        let current = (f64::from(cruise.get_speed()) * unit + 0.5).trunc();
        let activation_request = if cc.get_enabled() {
            !cruise.get_enabled()
        } else {
            cs.get_activate_cruise() > 0
        };
        let mut button = 0;
        let mut activated = false;
        if activation_request {
            if (hud.get_lead_visible() || f64::from(cs.get_v_ego()) * 3.6 > 10.)
                && self.activation == 0
            {
                button = 1;
                self.activation = 1;
                activated = true;
            }
        } else if cc.get_enabled() {
            if resume {
                button = 1;
            } else if target < current && current >= 31. && settings.speed_from_pcm != 1 {
                button = 2;
            } else if target > current && current < 160. && settings.speed_from_pcm != 1 {
                button = 1;
            }
        }
        if cs.get_brake_pressed() || cs.get_gas_pressed() {
            self.activation = 0;
        }
        if button == 0 {
            self.count = 0;
            self.previous_speed = current;
            return Ok(0);
        }
        let difference = self.previous_speed - current;
        if state.cruise_buttons.back().copied().unwrap_or(0) != 0 {
            self.last_frame = i64::from(frame);
            self.wait = settings.spam[1];
            self.count = 0;
        } else if self.count.abs() >= settings.spam[0] || difference.abs() > 0. {
            self.last_frame = i64::from(frame);
            self.wait = if self.count.abs() >= settings.spam[0] {
                settings.spam[1]
            } else {
                7
            };
            self.count = 0;
        }
        self.previous_speed = current;
        if i64::from(frame) - self.last_frame > i64::from(self.wait)
            || activated
            || (resume && frame.is_multiple_of(2))
        {
            self.count += if button == 1 { 1 } else { -1 };
            return Ok(button);
        }
        self.count = 0;
        Ok(0)
    }

    pub fn messages(
        &mut self,
        writer: &mut CanWriter,
        input: (car_control::Reader<'_>, &State),
        context: (&Settings, u32, &BTreeMap<&str, Values>),
    ) -> Result<Vec<Frame>, Error> {
        let (cc, state) = input;
        let (settings, frame, captures) = context;
        let cs = state.out.get_root_as_reader::<car_state::Reader<'_>>()?;
        if cs.get_brake_pressed() || cs.get_brake_hold_active() || cs.get_parking_brake() {
            return Ok(Vec::new());
        }
        let mut result = Vec::new();
        if state.config.flags & f::CANFD == 0 {
            let Some(clu) = captures.get("clu11") else {
                return Ok(result);
            };
            if cc.get_cruise_control()?.get_cancel() {
                result.push(legacy_steering::clu_cancel(
                    writer,
                    clu,
                    (state.config.flags, frame),
                )?);
            }
            if self.last_frame != i64::from(frame) {
                let button = self.spam(input, settings, frame)?;
                if matches!(button, 1 | 2)
                    && cs.get_cruise_state()?.get_enabled()
                    && !cc.get_cruise_control()?.get_cancel()
                {
                    result.push(legacy_steering::clu_button(
                        writer,
                        clu,
                        state.config.flags,
                        f64::from(button),
                    )?);
                }
            }
        } else {
            let alternate = state.config.flags & f::ALT_BUTTONS != 0;
            if alternate {
                if let Some(values) = captures.get("cruise_buttons_msg") {
                    let fresh = state
                        .inputs
                        .pt
                        .dbc
                        .names
                        .get(state.config.button_message())
                        .and_then(|addr| state.inputs.pt.states.get(addr))
                        .and_then(|s| s.all_values.first())
                        .is_some_and(|samples| !samples.is_empty());
                    if fresh {
                        self.alternate_values = Some(values.clone());
                        self.alternate_count = 0;
                    } else {
                        if self.alternate_values.is_none() {
                            self.alternate_values = Some(values.clone());
                        }
                        self.alternate_count += 1;
                    }
                }
            }
            if (f64::from(frame) - self.last_frame.to_f64().ok_or(Error::Numeric)?) * 0.01 > 0.25
                && cc.get_cruise_control()?.get_cancel()
            {
                self.diagnostics.push("cruiseControl.cancel222222".into());
                if alternate {
                    if let Some(values) = self.alternate_values.as_mut() {
                        result.push(canfd_buttons::alt_buttons(
                            writer,
                            (
                                state.config.bus,
                                state.config.flags,
                                4.,
                                f64::from(self.alternate_count),
                            ),
                            values,
                        )?);
                    }
                } else {
                    for _ in 0..20 {
                        result.push(canfd_buttons::buttons(
                            writer,
                            state.config.bus,
                            state.buttons_counter + 1.,
                            4.,
                        )?);
                    }
                }
                self.last_frame = i64::from(frame);
            }
            if self.last_frame != i64::from(frame)
                && (!alternate || self.alternate_values.is_some())
            {
                let button = self.spam(input, settings, frame)?;
                if button > 0 {
                    let frame = if alternate {
                        let values = self.alternate_values.as_mut().ok_or(Error::Numeric)?;
                        canfd_buttons::alt_buttons(
                            writer,
                            (
                                state.config.bus,
                                state.config.flags,
                                f64::from(button),
                                f64::from(self.alternate_count),
                            ),
                            values,
                        )?
                    } else {
                        canfd_buttons::buttons(
                            writer,
                            state.config.bus,
                            state.buttons_counter + 1.,
                            f64::from(button),
                        )?
                    };
                    for _ in 0..settings.spam[2] {
                        result.push(frame.clone());
                    }
                    self.alternate_count += 1;
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::{
        bus::CanBus,
        config::CarConfig,
        limits::TorqueLimits,
        state::CanSetup,
        wire::values,
    };
    use capnp::message::Builder;
    use openpilot_params::Params;
    use std::path::Path;

    fn alt_state(hda2: bool) -> (State, CanWriter, Settings) {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let flags = f::CANFD | f::ALT_BUTTONS | if hda2 { f::HDA2 } else { 0 };
        let cfg = CarConfig {
            candidate: "KIA_EV6".into(),
            flags,
            ext_flags: 0,
            bsm: true,
            longitudinal: false,
            pcm: true,
            wheel_speed_factor: 1.,
            wheelbase: 2.9,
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
        };
        let state = State::new(
            cfg,
            params,
            CanSetup {
                path: &path,
                fingerprints: &[],
                now_ns: 0,
            },
        )
        .unwrap();
        let writer = CanWriter::from_dbc(std::sync::Arc::clone(&state.inputs.pt.dbc));
        let settings = Settings::new(TorqueLimits::new("KIA_EV6", flags), &state.settings).unwrap();
        (state, writer, settings)
    }

    #[test]
    fn canfd_alt_buttons_sends_cancel_and_pcm_speed_spam_frames() {
        let (mut state, mut writer, mut settings) = alt_state(true);
        settings.spam = [2, 12, 3];
        let mut cs_msg = Builder::new_default();
        {
            let mut cs = cs_msg.init_root::<car_state::Builder>();
            cs.set_v_ego(20.0);
            let mut cruise = cs.init_cruise_state();
            cruise.set_enabled(true);
            cruise.set_speed(80.0 / 3.6);
        }
        state
            .commit(cs_msg.get_root_as_reader().unwrap())
            .unwrap();

        let alt_addr = state.inputs.pt.dbc.names["CRUISE_BUTTONS_ALT"];
        let mut captures = BTreeMap::new();
        captures.insert(
            "cruise_buttons_msg",
            values(&[("COUNTER", 5.), ("CRUISE_BUTTONS", 0.)]),
        );

        // Cancel sends 1 CRUISE_BUTTONS_ALT frame on ECAN (HDA2) with button=4.
        let mut cc_cancel = Builder::new_default();
        {
            let mut cc = cc_cancel.init_root::<car_control::Builder>();
            cc.set_enabled(true);
            cc.init_cruise_control().set_cancel(true);
        }
        let mut buttons = Buttons::default();
        let cancel_frames = buttons
            .messages(
                &mut writer,
                (cc_cancel.get_root_as_reader().unwrap(), &state),
                (&settings, 30, &captures),
            )
            .unwrap();
        assert_eq!(cancel_frames.len(), 1);
        assert_eq!(cancel_frames[0].address, alt_addr);
        assert_eq!(cancel_frames[0].bus, 0);

        // PCM speed mismatch sends spam[2] CRUISE_BUTTONS_ALT frames for RES_ACCEL.
        let mut cc_speed = Builder::new_default();
        {
            let mut cc = cc_speed.init_root::<car_control::Builder>();
            cc.set_enabled(true);
            cc.init_hud_control().set_set_speed(90.0 / 3.6);
        }
        // First speed tick establishes previous_speed = 80 (difference resets wait to 7 frames).
        buttons
            .messages(
                &mut writer,
                (cc_speed.get_root_as_reader().unwrap(), &state),
                (&settings, 50, &captures),
            )
            .unwrap();
        let spam_frames = buttons
            .messages(
                &mut writer,
                (cc_speed.get_root_as_reader().unwrap(), &state),
                (&settings, 60, &captures),
            )
            .unwrap();
        assert_eq!(spam_frames.len(), 3);
        assert!(spam_frames.iter().all(|f| f.address == alt_addr && f.bus == 0));
    }
}
