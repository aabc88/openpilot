//! Robot face that replaces the C4 onroad view when `NewUi` is 3
//! (`mici/onroad/robot_face.py`, `robot_face_model.py`, `robot_face_music.py`).
//!
//! Display only: alerts are still drawn on top by the road view, and nothing
//! here reads or changes driving control. Motion and moods live in [`model`],
//! music / beat detection lives in [`music`], and rendering lives in [`paint`].

pub mod model;
pub mod music;
pub(crate) mod paint;

#[cfg(test)]
mod tests;

use crate::{context::Context, state::messages};
use model::{FaceInputs, FaceModel, Rng, DM_ALERTS};
use music::{BeatTracker, PhoneMusic, SteadyBeat, CAPTURE_DELAY};
use openpilot_cereal::{
    car_capnp::{car_control::h_u_d_control::AudibleAlert, car_state::GearShifter},
    log_capnp::{onroad_event::EventName, LaneChangeDirection, LaneChangeState},
};
use openpilot_ui_framework::{
    canvas::Canvas,
    draw::{Draw, PixelBuffer, TextureResource},
    geometry::Rect,
    Error,
};
use std::{io::Cursor, time::Duration};

/// `ui_state.robot_ui` while onroad: only `NewUi` 3 shows the robot face.
pub fn replaces_view(started: bool, new_ui: i32) -> bool {
    started && new_ui == 3
}

pub struct RobotFace {
    model: FaceModel,
    last: Option<f64>,
    beat: BeatTracker,
    phone: PhoneMusic,
    steady: SteadyBeat,
    mic: Option<openpilot_msgq::Subscriber>,
    mic_attempted: bool,
    _glow: Option<Box<dyn TextureResource>>,
    glow_id: Option<u32>,
}

impl RobotFace {
    pub fn new(canvas: &mut Canvas) -> Result<Self, Error> {
        let rgba = paint::glow_rgba_128();
        let tex = canvas.upload_image(PixelBuffer {
            dimensions: (paint::GLOW_TEX_SIZE, paint::GLOW_TEX_SIZE),
            rgba: &rgba,
        })?;
        let glow_id = Some(tex.id());
        Ok(Self {
            model: FaceModel::new(Rng::from_entropy()),
            last: None,
            beat: BeatTracker::new(),
            phone: PhoneMusic::new(),
            steady: SteadyBeat::default(),
            mic: None,
            mic_attempted: false,
            _glow: Some(tex),
            glow_id,
        })
    }

    #[cfg(test)]
    pub(crate) fn with_parts(
        glow_id: Option<u32>,
        model: FaceModel,
        phone: PhoneMusic,
    ) -> Self {
        Self {
            model,
            last: None,
            beat: BeatTracker::new(),
            phone,
            steady: SteadyBeat::default(),
            mic: None,
            mic_attempted: true,
            _glow: None,
            glow_id,
        }
    }

    pub fn model(&self) -> &FaceModel {
        &self.model
    }

    pub fn model_mut(&mut self) -> &mut FaceModel {
        &mut self.model
    }

    /// Reads this frame's inputs from [`Context`], updates the music detectors
    /// and face model, and renders into `rect`.
    pub fn render(
        &mut self,
        context: &Context,
        rect: Rect,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let now = (context.now_monotonic)();
        let dt = match self.last.replace(now) {
            Some(prev) => (now - prev).max(0.0),
            None => 0.0,
        };
        let (mut inp, alert_silent) = Self::read_inputs(context)?;
        let chunks = self.drain_audio_chunks();
        self.listen_bytes(dt, now, alert_silent, &chunks, &mut inp);
        self.model.update(dt, &inp);
        paint::paint_face(&self.model, rect, self.glow_id, draw)
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint_inputs(
        &mut self,
        dt: f64,
        now: f64,
        alert_silent: bool,
        audio_chunks: &[(&[i16], f64)],
        mut inp: FaceInputs,
        rect: Rect,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let beats = self.beat.advance(dt);
        let steady = self.steady.advance(dt);
        let heard = if alert_silent {
            for &(samples, stamped) in audio_chunks {
                self.beat
                    .feed_i16(samples, (now - stamped).max(0.0) + CAPTURE_DELAY);
            }
            self.beat.locked
        } else {
            false
        };
        if heard {
            inp.music_on = true;
            inp.music_beats = beats;
            inp.music_period = self.beat.period;
        } else if self.phone.playing(now) {
            inp.music_on = true;
            inp.music_beats = steady;
            inp.music_period = self.steady.period;
        }
        self.model.update(dt, &inp);
        paint::paint_face(&self.model, rect, self.glow_id, draw)
    }

    fn listen_bytes(
        &mut self,
        dt: f64,
        now: f64,
        alert_silent: bool,
        chunks: &[(Vec<u8>, f64)],
        inp: &mut FaceInputs,
    ) {
        let beats = self.beat.advance(dt);
        let steady = self.steady.advance(dt);
        let heard = if alert_silent {
            for (bytes, stamped) in chunks {
                self.beat
                    .feed_pcm_le_bytes(bytes, (now - *stamped).max(0.0) + CAPTURE_DELAY);
            }
            self.beat.locked
        } else {
            false
        };
        if heard {
            inp.music_on = true;
            inp.music_beats = beats;
            inp.music_period = self.beat.period;
        } else if self.phone.playing(now) {
            inp.music_on = true;
            inp.music_beats = steady;
            inp.music_period = self.steady.period;
        }
    }

    fn drain_audio_chunks(&mut self) -> Vec<(Vec<u8>, f64)> {
        if !self.mic_attempted {
            self.mic_attempted = true;
            let cap = openpilot_messaging::services::lookup("rawAudioData")
                .map_or(256_000, |s| s.queue_size);
            self.mic = openpilot_msgq::Subscriber::for_runtime("rawAudioData", false, cap).ok();
        }
        let Some(sub) = &mut self.mic else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..64 {
            match sub.receive(Duration::ZERO) {
                Ok(Some(bytes)) => {
                    if let Ok(reader) = capnp::serialize::read_message(
                        Cursor::new(&bytes),
                        capnp::message::ReaderOptions::new(),
                    ) {
                        if let Ok(event) =
                            reader.get_root::<openpilot_cereal::log_capnp::event::Reader<'_>>()
                        {
                            let stamped = (event.get_log_mono_time() as f64) * 1e-9;
                            if let Ok(
                                openpilot_cereal::log_capnp::event::Which::RawAudioData(Ok(audio)),
                            ) = event.which()
                            {
                                if let Ok(data) = audio.get_data() {
                                    out.push((data.to_vec(), stamped));
                                }
                            }
                        }
                    }
                }
                _ => break,
            }
        }
        out
    }

    fn read_inputs(context: &Context) -> Result<(FaceInputs, bool), Error> {
        let started_frame = context.ui.borrow().started_frame;
        let messages = context.messages.borrow();
        let state = &messages.state;

        let fresh = |name: &str| -> Result<bool, Error> {
            let topic = state.topic(name).map_err(crate::Error::from)?;
            Ok(topic.alive && topic.valid && topic.receive_frame >= started_frame)
        };
        let seen = |name: &str| -> Result<bool, Error> {
            let topic = state.topic(name).map_err(crate::Error::from)?;
            Ok(topic.receive_frame >= started_frame)
        };

        let car_ok = fresh("carState")?;
        let sd_ok = fresh("selfdriveState")?;
        let cs = messages::car_state(state)?;
        let ss = messages::selfdrive_state(state)?;
        let alert_silent = ss.get_alert_sound() == Ok(AudibleAlert::None);
        let alert = if sd_ok {
            let raw = ss
                .get_alert_type()
                .map_err(crate::Error::from)?
                .to_str()
                .map_err(crate::Error::from)?;
            raw.split('/').next().unwrap_or("").to_owned()
        } else {
            String::new()
        };
        let lat = fresh("carControl")? && messages::car_control(state)?.get_lat_active();
        let v_ego = if car_ok { f64::from(cs.get_v_ego()) } else { 0.0 };

        let mut inp = FaceInputs {
            session: started_frame,
            engaged: (sd_ok && ss.get_enabled()) || lat,
            left_blinker: car_ok && cs.get_left_blinker(),
            right_blinker: car_ok && cs.get_right_blinker(),
            steer_deg: if car_ok {
                -f64::from(cs.get_steering_angle_deg())
            } else {
                0.0
            },
            v_ego,
            a_ego: if car_ok { f64::from(cs.get_a_ego()) } else { 0.0 },
            standstill: car_ok && cs.get_standstill(),
            dm_alert: DM_ALERTS.iter().any(|prefix| alert.starts_with(prefix)),
            fcw: alert.to_ascii_lowercase().contains("fcw")
                || alert.starts_with("forwardCollision"),
            blindspot_left: car_ok && cs.get_left_blindspot(),
            blindspot_right: car_ok && cs.get_right_blindspot(),
            gas: car_ok && cs.get_gas_pressed(),
            hazard: car_ok && cs.get_left_blinker() && cs.get_right_blinker(),
            gear: if car_ok {
                gear_name(cs.get_gear_shifter()).to_owned()
            } else {
                String::new()
            },
            seatbelt_off: car_ok && cs.get_seatbelt_unlatched(),
            override_steer: car_ok && cs.get_steering_pressed(),
            set_speed: if car_ok {
                let cluster = f64::from(cs.get_v_cruise_cluster());
                if cluster != 0.0 {
                    cluster
                } else {
                    f64::from(cs.get_v_cruise())
                }
            } else {
                0.0
            },
            ..FaceInputs::default()
        };

        if fresh("modelV2")? {
            let meta = messages::model(state)?
                .get_meta()
                .map_err(crate::Error::from)?;
            inp.lane_phase = match meta.get_lane_change_state() {
                Ok(LaneChangeState::LaneChangeStarting) => 1,
                Ok(LaneChangeState::LaneChangeFinishing) => 2,
                _ => 0,
            };
            inp.lane_dir = match meta.get_lane_change_direction() {
                Ok(LaneChangeDirection::Left) => -1,
                Ok(LaneChangeDirection::Right) => 1,
                _ => 0,
            };
        }

        if fresh("radarState")? {
            let lead = messages::radar_state(state)?
                .get_lead_one()
                .map_err(crate::Error::from)?;
            if lead.get_status() {
                inp.lead_d = f64::from(lead.get_d_rel());
                inp.lead_v = f64::from(lead.get_v_lead());
            }
        }

        if lat {
            let torque = if fresh("carOutput")? {
                messages::car_output(state)?
                    .get_actuators_output()
                    .map_err(crate::Error::from)?
                    .get_torque()
            } else {
                messages::car_control(state)?
                    .get_actuators()
                    .map_err(crate::Error::from)?
                    .get_torque()
            };
            inp.steer_torque = -f64::from(torque);
        }

        if fresh("controlsState")? {
            inp.lat_accel =
                -f64::from(messages::controls_state(state)?.get_curvature()) * v_ego * v_ego;
        }

        let (mut has_cutin, mut has_slow_steer) = (false, false);
        if seen("onroadEvents")? {
            for event in messages::onroad_events(state)? {
                match event.get_name() {
                    Ok(EventName::RadarCutin) => has_cutin = true,
                    Ok(EventName::BelowSteerSpeed) => has_slow_steer = true,
                    _ => {}
                }
            }
        }
        inp.cutin = has_cutin || alert == "radarCutin";
        inp.slow_steer = has_slow_steer || alert == "belowSteerSpeed";

        Ok((inp, alert_silent))
    }
}

fn gear_name(gear: Result<GearShifter, capnp::NotInSchema>) -> &'static str {
    match gear {
        Ok(GearShifter::Unknown) => "unknown",
        Ok(GearShifter::Park) => "park",
        Ok(GearShifter::Drive) => "drive",
        Ok(GearShifter::Neutral) => "neutral",
        Ok(GearShifter::Reverse) => "reverse",
        Ok(GearShifter::Sport) => "sport",
        Ok(GearShifter::Low) => "low",
        Ok(GearShifter::Brake) => "brake",
        Ok(GearShifter::Eco) => "eco",
        Ok(GearShifter::Manumatic) => "manumatic",
        Err(_) => "",
    }
}
