//! One final-source invalidation snapshot shared by the model and HUD layers.
use crate::{
    state::{messages, Status, UiState},
    Error,
};
use openpilot_messaging::state::State as Messages;
use std::{cell::RefCell, rc::Rc};
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Mode {
    Large(bool),
    Compact((bool, i32)),
}
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub identity: u64,
    pub connected: bool,
    pub stream: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ModelKey {
    started_frame: i64,
    status: Status,
    lat_active: bool,
    show_radar_info: i32,
    is_metric: bool,
    stream: i32,
    experimental: bool,
    throttle: bool,
    calibration: i64,
    car_params: i64,
    model_valid: bool,
    model_alive: bool,
    radar_valid: bool,
    radar_alive: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    started_frame: i64,
    status: Status,
    camera: u64,
    connected: bool,
    stream: i32,
    mode: Mode,
    enabled: bool,
    experimental: bool,
    cruise: f64,
    gear: u16,
    pedals: [bool; 3],
    soft_hold: i16,
    carrot_cruise: i16,
    x_state: i32,
    traffic: i32,
    throttle: bool,
    carrot_traffic: i32,
    suspended: bool,
    observation: u8,
    assist: u8,
    display: (u8, bool, bool),
    lead_one: bool,
    track: i32,
    lead_two: bool,
    calibration: i64,
    health: [bool; 10],
    gpu: [bool; 3],
    recovery: Option<(String, String)>,
    comma_temperature_badge: Option<(String, [u8; 3])>,
    jetlink_temperature_badge: Option<(String, [u8; 3])>,
}
impl Key {
    /// Source tuple order, also used by the real cereal boundary regression.
    pub fn values(&self) -> serde_json::Value {
        serde_json::json!([
            self.started_frame,
            self.status,
            self.camera,
            self.connected,
            self.stream,
            self.mode,
            self.enabled,
            self.experimental,
            self.cruise,
            self.gear,
            self.pedals[0],
            self.pedals[1],
            self.pedals[2],
            self.soft_hold,
            self.carrot_cruise,
            self.x_state,
            self.traffic,
            self.throttle,
            self.carrot_traffic,
            self.suspended,
            self.observation,
            self.assist,
            self.display,
            self.lead_one,
            self.track,
            self.lead_two,
            self.calibration,
            self.health[0],
            self.health[1],
            self.health[2],
            self.health[3],
            self.health[4],
            self.health[5],
            self.health[6],
            self.health[7],
            self.health[8],
            self.health[9],
            self.gpu[0],
            self.gpu[1],
            self.gpu[2],
            self.recovery,
            self.comma_temperature_badge,
            self.jetlink_temperature_badge
        ])
    }
}
#[derive(Clone, Debug)]
pub struct State {
    pub key: Option<Key>,
    pub model_key: Option<ModelKey>,
    pub enabled: bool,
    pub urgent: bool,
    include_hud: bool,
}
impl Default for State {
    fn default() -> Self {
        Self::new(true)
    }
}
pub type Shared = Rc<RefCell<State>>;
fn raw<T: Into<u16>>(value: Result<T, capnp::NotInSchema>) -> u16 {
    value.map(Into::into).unwrap_or_else(|e| e.0)
}
impl State {
    pub fn new(include_hud: bool) -> Self {
        Self {
            key: None,
            model_key: None,
            enabled: false,
            urgent: false,
            include_hud,
        }
    }
    pub fn update(
        &mut self,
        ui: &UiState,
        sm: &Messages,
        camera: Camera,
        mode: Mode,
        mouse_events: bool,
    ) -> Result<(), Error> {
        let cs = messages::car_state(sm)?;
        let ss = messages::selfdrive_state(sm)?;
        let lp = messages::longitudinal_plan(sm)?;
        self.enabled = ui.started;
        self.urgent = raw(ss.get_alert_size()) != 0
            || raw(ss.get_alert_hud_visual()) != 0
            || cs.get_left_blindspot()
            || cs.get_right_blindspot()
            || raw(messages::model(sm)?.get_meta()?.get_lane_change_state()) != 0
            || mouse_events;
        let model_topic = sm.topic("modelV2")?;
        let radar_topic = sm.topic("radarState")?;
        let calibration = sm.topic("liveCalibration")?.receive_frame;
        let car_params = sm.topic("carParams").map_or(0, |topic| topic.receive_frame);
        let show_radar_info = ui.slow.show_radar_info;
        self.model_key = Some(ModelKey {
            started_frame: ui.started_frame,
            status: ui.status,
            lat_active: ui.lat_active,
            show_radar_info,
            is_metric: if show_radar_info > 0 {
                ui.realtime.value.is_metric
            } else {
                false
            },
            stream: camera.stream,
            experimental: ss.get_experimental_mode(),
            throttle: lp.get_allow_throttle(),
            calibration,
            car_params,
            model_valid: model_topic.valid,
            model_alive: model_topic.alive,
            radar_valid: radar_topic.valid,
            radar_alive: radar_topic.alive,
        });
        if !self.include_hud {
            self.key = None;
            return Ok(());
        }
        let cm = messages::carrot_man(sm)?;
        let radar = messages::radar_state(sm)?;
        let mut health = [false; 10];
        for (index, name) in [
            "modelV2",
            "carState",
            "radarState",
            "longitudinalPlan",
            "carrotMan",
        ]
        .into_iter()
        .enumerate()
        {
            let topic = sm.topic(name)?;
            health[index * 2] = topic.valid;
            health[index * 2 + 1] = topic.alive;
        }
        self.key = Some(Key {
            started_frame: ui.started_frame,
            status: ui.status,
            camera: camera.identity,
            connected: camera.connected,
            stream: camera.stream,
            mode,
            enabled: ss.get_enabled(),
            experimental: ss.get_experimental_mode(),
            cruise: f64::from(cs.get_v_cruise_cluster()),
            gear: raw(cs.get_gear_shifter()),
            pedals: [
                cs.get_brake_pressed(),
                cs.get_gas_pressed(),
                cs.get_brake_hold_active(),
            ],
            soft_hold: cs.get_soft_hold_active(),
            carrot_cruise: cs.get_carrot_cruise(),
            x_state: lp.get_x_state(),
            traffic: lp.get_traffic_state(),
            throttle: lp.get_allow_throttle(),
            carrot_traffic: cm.get_traffic_state(),
            suspended: lp.get_signal_detection_suspended(),
            observation: lp.get_signal_observation_color(),
            assist: lp.get_signal_assist_action(),
            display: crate::signal_display::signal_display_status(),
            lead_one: radar.get_lead_one()?.get_status(),
            track: radar.get_lead_one()?.get_radar_track_id(),
            lead_two: radar.get_lead_two()?.get_status(),
            calibration,
            health,
            gpu: [
                ui.slow.usbgpu_active,
                ui.slow.usbgpu_loading,
                ui.slow.usbgpu_startup_failed,
            ],
            recovery: ui
                .slow
                .recovery_badge
                .as_ref()
                .map(|b| (b.text.clone(), b.style.clone())),
            comma_temperature_badge: ui.comma_temperature_badge.clone(),
            jetlink_temperature_badge: ui.slow.jetlink_temperature_badge.clone(),
        });
        Ok(())
    }
    pub fn control(&self, index: u64) -> openpilot_ui_framework::overlay::Control {
        openpilot_ui_framework::overlay::Control {
            index: index as i64,
            enabled: self.enabled,
            urgent: self.urgent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{params::store::Store, state::ModelStatus};
    use openpilot_cereal::log_capnp::event;
    use tempfile::tempdir;

    fn camera() -> Camera {
        Camera {
            identity: 1,
            connected: true,
            stream: 0,
        }
    }

    #[test]
    fn compact_model_key_ignores_hud_only_changes_and_tracks_discrete_model_transitions() {
        let tmp = tempdir().unwrap();
        let params = Store::new(openpilot_params::Params::open(tmp.path(), "params").unwrap());
        let mut ui = UiState::new(&params, 0.0, ModelStatus::default()).unwrap();
        ui.started = true;
        let mut sm = Messages::new(&messages::services(false), Default::default()).unwrap();
        let mut state = State::new(false);

        state
            .update(&ui, &sm, camera(), Mode::Compact((false, 0)), false)
            .unwrap();
        assert!(state.key.is_none());
        let first = state.model_key.clone().unwrap();

        // HUD-only changes (carState cruise/pedals, temperature badges) keep model_key unchanged.
        let mut msg = capnp::message::Builder::new_default();
        let mut ev = msg.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        let mut cs = ev.init_car_state();
        cs.set_v_cruise_cluster(80.0);
        cs.set_brake_pressed(true);
        sm.update(1.0, &[capnp::serialize::write_message_to_words(&msg)])
            .unwrap();
        ui.comma_temperature_badge = Some(("C 65.0°C".into(), [255, 255, 0]));
        ui.slow.jetlink_temperature_badge = Some(("J 60.0°C".into(), [170, 255, 0]));
        state
            .update(&ui, &sm, camera(), Mode::Compact((false, 0)), false)
            .unwrap();
        assert_eq!(state.model_key.as_ref(), Some(&first));

        // Discrete model transition invalidates model_key immediately.
        ui.lat_active = true;
        state
            .update(&ui, &sm, camera(), Mode::Compact((false, 0)), false)
            .unwrap();
        assert_ne!(state.model_key.as_ref(), Some(&first));
    }

    #[test]
    fn large_overlay_key_tracks_comma_and_jetlink_temperature_badges() {
        let tmp = tempdir().unwrap();
        let params = Store::new(openpilot_params::Params::open(tmp.path(), "params").unwrap());
        let mut ui = UiState::new(&params, 0.0, ModelStatus::default()).unwrap();
        ui.started = true;
        let sm = Messages::new(&messages::services(true), Default::default()).unwrap();
        let mut state = State::new(true);

        state
            .update(&ui, &sm, camera(), Mode::Large(false), false)
            .unwrap();
        let base_key = state.key.clone().unwrap();
        let base_model = state.model_key.clone().unwrap();

        ui.comma_temperature_badge = Some(("C 65.0°C".into(), [255, 255, 0]));
        state
            .update(&ui, &sm, camera(), Mode::Large(false), false)
            .unwrap();
        let with_comma = state.key.clone().unwrap();
        assert_ne!(with_comma, base_key);
        assert_eq!(state.model_key.as_ref(), Some(&base_model));

        ui.slow.jetlink_temperature_badge = Some(("J 60.0°C".into(), [170, 255, 0]));
        state
            .update(&ui, &sm, camera(), Mode::Large(false), false)
            .unwrap();
        let with_both = state.key.clone().unwrap();
        assert_ne!(with_both, with_comma);

        // Clearing stale badge invalidates cache too.
        ui.comma_temperature_badge = None;
        state
            .update(&ui, &sm, camera(), Mode::Large(false), false)
            .unwrap();
        assert_ne!(state.key.as_ref(), Some(&with_both));
    }
}
