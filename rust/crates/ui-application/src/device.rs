//! ui_state.Device brightness and wakefulness; emits ordered hardware effects.
use crate::{
    state::{messages, UiState},
    Error,
};
use num_traits::ToPrimitive;
use openpilot_messaging::state::State;
use serde::Serialize;
use std::path::{Path, PathBuf};

const BRIGHTNESS_HOLD_S: f64 = 1.0;
const SCREEN_OFF_TOUCH_WAKE_S: f64 = 5.0;
const SELFDRIVE_STALE_S: f64 = 1.0;
const DOOR_WAKE_PATH: &str = "/dev/shm/params/d/OffroadDoorOpen";

/// Matches `offroad_presentation.py:DoorWake`: consume only new closed-to-open
/// edges from the existing offroad CAN reader.
struct DoorWake {
    path: PathBuf,
    last_open: bool,
    need_baseline: bool,
}

impl DoorWake {
    fn new(path: PathBuf) -> Self {
        let last_open = Self::read_path(&path).unwrap_or(false);
        Self {
            path,
            last_open,
            need_baseline: false,
        }
    }

    fn read_path(path: &Path) -> Option<bool> {
        use std::io::Read;
        let mut buf = Vec::with_capacity(8);
        std::fs::File::open(path)
            .ok()?
            .take(8)
            .read_to_end(&mut buf)
            .ok()?;
        match buf.trim_ascii() {
            b"0" => Some(false),
            b"1" => Some(true),
            _ => None,
        }
    }

    fn poll(&mut self, offroad: bool) -> bool {
        if !offroad {
            self.need_baseline = true;
            return false;
        }
        if self.need_baseline {
            self.last_open = Self::read_path(&self.path).unwrap_or(false);
            self.need_baseline = false;
            return false;
        }
        let Some(opened) = Self::read_path(&self.path) else {
            return false;
        };
        let wake = !self.last_open && opened;
        self.last_open = opened;
        wake
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum Effect {
    Brightness(i32),
    DisplayPower(bool),
    InteractiveTimeout,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Input<'a> {
    pub now: f64,
    pub left_down: bool,
    pub left_pressed: bool,
    pub brightness_worker_busy: bool,
    pub exposure_percent: f64,
    pub selfdrive_receive_time: f64,
    pub alert_size: u16,
    pub alert_type: &'a str,
}
pub fn selfdrive_alert(sm: &State) -> Result<(f64, u16, &str), Error> {
    let topic = sm.topic("selfdriveState")?;
    let ss = messages::selfdrive_state(sm)?;
    let alert_size = ss
        .get_alert_size()
        .map(u16::from)
        .unwrap_or_else(|error| error.0);
    let alert_type = ss.get_alert_type()?.to_str().unwrap_or_default();
    Ok((topic.receive_time, alert_size, alert_type))
}
fn alert_visible(state: &UiState, input: Input<'_>) -> bool {
    if !state.started {
        return false;
    }
    let stale = input.now - input.selfdrive_receive_time > SELFDRIVE_STALE_S;
    stale || (input.alert_size != 0 && !input.alert_type.starts_with("dashcamMode/"))
}
#[derive(Clone, Copy)]
pub struct Config {
    pub big: bool,
    pub pc: bool,
    pub mici: bool,
    pub target_fps: i32,
}
#[derive(Serialize)]
pub struct Device {
    pub awake: bool,
    pub interaction_time: f64,
    pub override_interactive_timeout: Option<i32>,
    pub offroad_brightness: i32,
    pub last_brightness: i32,
    pub brightness_filter: f64,
    pub brightness_hold_until: f64,
    pub screen_off_wake_until: f64,
    ignition: bool,
    previous_timed_out: bool,
    big: bool,
    pc: bool,
    mici: bool,
    default_brightness: i32,
    alpha: f64,
    #[serde(skip)]
    target_fps: i32,
    #[serde(skip)]
    door_wake: DoorWake,
}
impl Device {
    pub fn new(config: Config) -> Self {
        Self::with_door_path(config, PathBuf::from(DOOR_WAKE_PATH))
    }
    fn with_door_path(config: Config, door_path: PathBuf) -> Self {
        let Config {
            big,
            pc,
            mici,
            target_fps,
        } = config;
        let brightness = if mici { 65 } else { 50 };
        let dt = 1.0 / f64::from(target_fps);
        Self {
            awake: true,
            interaction_time: -1.0,
            override_interactive_timeout: None,
            offroad_brightness: brightness,
            last_brightness: 0,
            brightness_filter: f64::from(brightness),
            brightness_hold_until: -1.0,
            screen_off_wake_until: 0.0,
            ignition: false,
            previous_timed_out: false,
            big,
            pc,
            mici,
            default_brightness: brightness,
            alpha: dt / (2.0 + dt),
            target_fps,
            door_wake: DoorWake::new(door_path),
        }
    }
    pub fn target_fps(&self) -> f64 {
        f64::from(self.target_fps)
    }
    pub fn timeout(&self, ignition: bool) -> i32 {
        self.override_interactive_timeout.unwrap_or(if ignition {
            if self.big {
                10
            } else {
                5
            }
        } else {
            30
        })
    }
    pub fn set_override_timeout(&mut self, timeout: Option<i32>, now: f64, ignition: bool) {
        self.override_interactive_timeout = timeout;
        self.reset_timeout(now, ignition);
    }
    fn reset_timeout(&mut self, now: f64, ignition: bool) {
        self.interaction_time = now + f64::from(self.timeout(ignition));
    }
    pub fn set_offroad_brightness(&mut self, brightness: Option<i32>) {
        self.offroad_brightness = brightness.unwrap_or(self.default_brightness).clamp(0, 100);
    }
    pub fn update(&mut self, state: &UiState, input: Input<'_>) -> Vec<Effect> {
        if self.interaction_time <= 0.0 {
            self.reset_timeout(input.now, state.ignition);
        }
        if self.brightness_hold_until < 0.0 {
            self.brightness_hold_until = input.now + BRIGHTNESS_HOLD_S;
        }
        let mut effects = Vec::new();
        // Source computes brightness using the previous awake state before the wake transition.
        let mut clipped = f64::from(self.offroad_brightness);
        if state.started && state.light_sensor >= 0.0 {
            clipped = state.light_sensor;
            clipped = if clipped <= 8.0 {
                clipped / 903.3
            } else {
                ((clipped + 16.0) / 116.0).powf(3.0)
            };
            clipped = (100.0 * clipped).clamp(10.0, 100.0);
            let ratio = state.slow.show_brightness_ratio;
            if ratio <= 0.0 {
                clipped *= (0.8 + (input.exposure_percent.clamp(0.0, 15.0) / 15.0) * (0.3 - 0.8))
                    .clamp(0.3, 0.8);
            } else if input.now >= self.brightness_hold_until {
                clipped *= ratio;
            }
        } else {
            self.brightness_hold_until = input.now + BRIGHTNESS_HOLD_S;
        }
        self.brightness_filter = (1.0 - self.alpha) * self.brightness_filter + self.alpha * clipped;
        // Python round is ties-to-even. Values are bounded by UI brightness parameters.
        let brightness = if self.awake {
            self.brightness_filter
                .round_ties_even()
                .to_i32()
                .unwrap_or(0)
        } else {
            0
        };
        if brightness != self.last_brightness && !input.brightness_worker_busy {
            effects.push(Effect::Brightness(brightness));
            self.last_brightness = brightness;
        }
        let ignition_off = !state.ignition && self.ignition;
        self.ignition = state.ignition;
        let touched = input.left_down || input.left_pressed;
        let door_opened = self.door_wake.poll(!state.started && !state.ignition);
        if ignition_off || door_opened || touched {
            self.reset_timeout(input.now, state.ignition);
            self.brightness_hold_until = input.now + BRIGHTNESS_HOLD_S;
        }
        let timed_out = input.now > self.interaction_time;
        if timed_out && !self.previous_timed_out {
            effects.push(Effect::InteractiveTimeout);
        }
        self.previous_timed_out = timed_out;
        if touched {
            self.screen_off_wake_until = input.now + SCREEN_OFF_TOUCH_WAKE_S;
        }
        let screen_off = self.mici
            && !state.slow.screen_on
            && input.now > self.screen_off_wake_until
            && !alert_visible(state, input);
        let awake = (state.ignition || !timed_out || self.pc) && !screen_off;
        if awake != self.awake {
            self.awake = awake;
            effects.push(Effect::DisplayPower(awake));
        }
        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ModelStatus;
    use openpilot_cereal::log_capnp::{event, selfdrive_state::AlertSize};
    use openpilot_params::Params;
    use tempfile::tempdir;

    fn ui_state(screen_on: Option<bool>, started: bool, ignition: bool) -> UiState {
        let tmp = tempdir().unwrap();
        let params = Params::open(tmp.path(), "ui").unwrap();
        if let Some(value) = screen_on {
            params.put_bool("ScreenOn", value).unwrap();
        }
        let mut ui = UiState::new(&params, 0.0, ModelStatus::default()).unwrap();
        ui.started = started;
        ui.ignition = ignition;
        ui
    }

    fn onroad_input<'a>(
        now: f64,
        selfdrive_receive_time: f64,
        alert_size: u16,
        alert_type: &'a str,
    ) -> Input<'a> {
        Input {
            now,
            selfdrive_receive_time,
            alert_size,
            alert_type,
            ..Input::default()
        }
    }

    #[test]
    fn mici_screen_off_policy_onroad_touch_alert_and_staleness() {
        let mut device = Device::new(Config {
            big: false,
            pc: false,
            mici: true,
            target_fps: 20,
        });
        let mut state = ui_state(Some(false), true, true);
        assert!(!state.slow.screen_on);

        // Fresh selfdriveState, no alert, no touch -> turns display off onroad.
        let effects = device.update(&state, onroad_input(100.0, 100.0, 0, ""));
        assert!(!device.awake);
        assert!(effects.contains(&Effect::DisplayPower(false)));

        // Touch via left_down wakes display for 5.0s.
        let mut touch_down = onroad_input(101.0, 101.0, 0, "");
        touch_down.left_down = true;
        let effects = device.update(&state, touch_down);
        assert!(device.awake);
        assert!(effects.contains(&Effect::DisplayPower(true)));
        device.update(&state, onroad_input(106.0, 106.0, 0, ""));
        assert!(device.awake);
        device.update(&state, onroad_input(106.01, 106.01, 0, ""));
        assert!(!device.awake);

        // Touch via left_pressed also wakes display for 5.0s.
        let mut touch_pressed = onroad_input(110.0, 110.0, 0, "");
        touch_pressed.left_pressed = true;
        device.update(&state, touch_pressed);
        assert!(device.awake);
        device.update(&state, onroad_input(115.0, 115.0, 0, ""));
        assert!(device.awake);
        device.update(&state, onroad_input(115.01, 115.01, 0, ""));
        assert!(!device.awake);

        // Non-dashcam alert wakes display.
        device.update(
            &state,
            onroad_input(120.0, 120.0, 2, "canError/immediateDisable"),
        );
        assert!(device.awake);

        // dashcamMode/* alert does not keep display awake.
        device.update(
            &state,
            onroad_input(121.0, 121.0, 1, "dashcamMode/permanent"),
        );
        assert!(!device.awake);

        // Exact 1.0s age is not stale; > 1.0s stale selfdriveState wakes display.
        device.update(&state, onroad_input(122.0, 121.0, 0, ""));
        assert!(!device.awake);
        device.update(&state, onroad_input(122.01, 121.0, 0, ""));
        assert!(device.awake);

        // Offroad does not consider onroad alerts/staleness visible.
        state.started = false;
        state.ignition = false;
        device.update(
            &state,
            onroad_input(123.0, 0.0, 2, "canError/immediateDisable"),
        );
        assert!(!device.awake);
    }

    #[test]
    fn non_mici_and_default_screen_on_stay_awake_onroad() {
        let state_off = ui_state(Some(false), true, true);
        let mut big_device = Device::new(Config {
            big: true,
            pc: false,
            mici: false,
            target_fps: 20,
        });
        big_device.update(&state_off, onroad_input(100.0, 100.0, 0, ""));
        assert!(big_device.awake);

        let state_default = ui_state(None, true, true);
        assert!(state_default.slow.screen_on);
        let mut mici_device = Device::new(Config {
            big: false,
            pc: false,
            mici: true,
            target_fps: 20,
        });
        mici_device.update(&state_default, onroad_input(100.0, 100.0, 0, ""));
        assert!(mici_device.awake);
    }

    #[test]
    fn selfdrive_alert_reads_capnp_state() {
        let mut sm = State::new(&["selfdriveState"], Default::default()).unwrap();
        let make = |size, kind: &str| {
            let mut message = capnp::message::Builder::new_default();
            let mut ev = message.init_root::<event::Builder<'_>>();
            ev.set_valid(true);
            let mut ss = ev.init_selfdrive_state();
            ss.set_alert_size(size);
            ss.set_alert_type(kind);
            capnp::serialize::write_message_to_words(&message)
        };

        sm.update(50.0, &[make(AlertSize::Mid, "canError/immediateDisable")])
            .unwrap();
        let (recv_time, size, kind) = selfdrive_alert(&sm).unwrap();
        assert_eq!((recv_time, size, kind), (50.0, 2, "canError/immediateDisable"));

        let state = ui_state(Some(false), true, true);
        let mut device = Device::new(Config {
            big: false,
            pc: false,
            mici: true,
            target_fps: 20,
        });
        device.update(&state, onroad_input(50.0, recv_time, size, kind));
        assert!(device.awake);

        sm.update(51.0, &[make(AlertSize::Small, "dashcamMode/permanent")])
            .unwrap();
        let (recv_time, size, kind) = selfdrive_alert(&sm).unwrap();
        assert_eq!((recv_time, size, kind), (51.0, 1, "dashcamMode/permanent"));
        device.update(&state, onroad_input(51.0, recv_time, size, kind));
        assert!(!device.awake);
    }

    #[test]
    fn brightness_hold_uses_monotonic_one_second_not_frame_count() {
        let mut device = Device::new(Config {
            big: false,
            pc: false,
            mici: true,
            target_fps: 20,
        });
        let mut state = ui_state(Some(true), true, true);
        state.light_sensor = 100.0;
        state.slow.show_brightness_ratio = 0.5;
        device.brightness_filter = 100.0;

        // 30 frames within < 1.0s must not expire the hold (unlike the old 20-frame counter).
        for step in 0..30 {
            let now = 10.0 + f64::from(step) * 0.03;
            device.update(&state, onroad_input(now, now, 0, ""));
            assert!((device.brightness_filter - 100.0).abs() < 1e-9);
        }

        // At now == 11.0 (>= hold_until), custom ratio applies immediately.
        device.update(&state, onroad_input(11.0, 11.0, 0, ""));
        assert!(device.brightness_filter < 99.5);

        // Touch re-arms the 1.0s hold (now + 1.0).
        let mut touch = onroad_input(11.5, 11.5, 0, "");
        touch.left_pressed = true;
        device.update(&state, touch);
        assert_eq!(device.brightness_hold_until, 12.5);
        device.brightness_filter = 100.0;
        device.update(&state, onroad_input(12.49, 12.49, 0, ""));
        assert!((device.brightness_filter - 100.0).abs() < 1e-9);
        device.update(&state, onroad_input(12.5, 12.5, 0, ""));
        assert!(device.brightness_filter < 99.5);

        // Offroad arms the hold to now + 1.0.
        state.started = false;
        device.update(&state, onroad_input(20.0, 20.0, 0, ""));
        assert_eq!(device.brightness_hold_until, 21.0);
        state.started = true;
        device.brightness_filter = 100.0;
        device.update(&state, onroad_input(20.5, 20.5, 0, ""));
        assert!((device.brightness_filter - 100.0).abs() < 1e-9);
        device.update(&state, onroad_input(21.0, 21.0, 0, ""));
        assert!(device.brightness_filter < 99.5);
    }

    #[test]
    fn offroad_door_wake_consumes_only_new_closed_to_open_edges() {
        let tmp = tempdir().unwrap();
        let door_path = tmp.path().join("OffroadDoorOpen");
        let offroad = ui_state(Some(true), false, false);
        let onroad = ui_state(Some(true), true, true);

        // Missing file at startup sets baseline to false; first creation with "1" wakes asleep display.
        let mut device = Device::with_door_path(
            Config {
                big: false,
                pc: false,
                mici: true,
                target_fps: 60,
            },
            door_path.clone(),
        );
        device.update(&offroad, onroad_input(10.0, 0.0, 0, ""));
        device.update(&offroad, onroad_input(41.0, 0.0, 0, ""));
        assert!(!device.awake);

        std::fs::write(&door_path, b"1\n").unwrap();
        let effects = device.update(&offroad, onroad_input(42.0, 0.0, 0, ""));
        assert!(device.awake);
        assert!(effects.contains(&Effect::DisplayPower(true)));
        assert_eq!(device.interaction_time, 72.0);
        assert_eq!(device.brightness_hold_until, 43.0);

        // Staying "1" does not wake again once timed out; malformed values do not reset edge state.
        device.update(&offroad, onroad_input(73.0, 0.0, 0, ""));
        assert!(!device.awake);
        std::fs::write(&door_path, b"bogus").unwrap();
        device.update(&offroad, onroad_input(74.0, 0.0, 0, ""));
        assert!(!device.awake);
        std::fs::write(&door_path, b"1").unwrap();
        device.update(&offroad, onroad_input(75.0, 0.0, 0, ""));
        assert!(!device.awake);

        // Closing ("0") then re-opening ("1") wakes again.
        std::fs::write(&door_path, b"0").unwrap();
        device.update(&offroad, onroad_input(76.0, 0.0, 0, ""));
        assert!(!device.awake);
        std::fs::write(&door_path, b"1").unwrap();
        let effects = device.update(&offroad, onroad_input(77.0, 0.0, 0, ""));
        assert!(device.awake);
        assert!(effects.contains(&Effect::DisplayPower(true)));

        // Going onroad and returning offroad while already "1" captures a fresh baseline (no spurious wake).
        device.update(&onroad, onroad_input(80.0, 80.0, 0, ""));
        device.update(&offroad, onroad_input(81.0, 80.0, 0, ""));
        device.update(&offroad, onroad_input(112.0, 80.0, 0, ""));
        assert!(!device.awake);
        device.update(&offroad, onroad_input(113.0, 80.0, 0, ""));
        assert!(!device.awake);

        // Pre-existing "1" at startup must not trigger a wake.
        let mut already_open = Device::with_door_path(
            Config {
                big: false,
                pc: false,
                mici: true,
                target_fps: 60,
            },
            door_path,
        );
        already_open.update(&offroad, onroad_input(10.0, 0.0, 0, ""));
        already_open.update(&offroad, onroad_input(41.0, 0.0, 0, ""));
        assert!(!already_open.awake);
        already_open.update(&offroad, onroad_input(42.0, 0.0, 0, ""));
        assert!(!already_open.awake);
    }
}
