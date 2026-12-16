use crate::{
    context::{Action, Confirmation, Context, Event},
    params::Read,
};
use openpilot_ui_framework::{callback::Callback, widget::DialogResult};
use std::{cell::Cell, rc::Rc};
#[derive(Clone, Copy)]
pub(crate) enum Key {
    Adb,
    Ssh,
    Joystick,
    Longitudinal,
    Alpha,
    Debug,
    /// Comma 4 only (mici `developer.py`); the large layout does not list it.
    LanePosition,
}
pub(crate) const KEYS: [Key; 7] = [
    Key::Adb,
    Key::Ssh,
    Key::Joystick,
    Key::Longitudinal,
    Key::Alpha,
    Key::Debug,
    Key::LanePosition,
];
impl Key {
    pub fn index(self) -> usize {
        match self {
            Self::Adb => 0,
            Self::Ssh => 1,
            Self::Joystick => 2,
            Self::Longitudinal => 3,
            Self::Alpha => 4,
            Self::Debug => 5,
            Self::LanePosition => 6,
        }
    }
    pub fn param(self) -> &'static str {
        match self {
            Self::Adb => "AdbEnabled",
            Self::Ssh => "SshEnabled",
            Self::Joystick => "JoystickDebugMode",
            Self::Longitudinal => "LongitudinalManeuverMode",
            Self::Alpha => "AlphaLongitudinalEnabled",
            Self::Debug => "ShowDebugInfo",
            Self::LanePosition => "ShowLanePosition",
        }
    }
}
pub(crate) struct Policy {
    pub context: Context,
    pub checked: [Rc<Cell<bool>>; 7],
    pub visible: [Cell<bool>; 7],
    long_enabled: Cell<bool>,
    is_release: bool,
}
impl Policy {
    pub fn new(context: Context) -> Result<Rc<Self>, crate::Error> {
        let is_release = if context.big {
            context.params.boolean("IsReleaseBranch")?
        } else {
            context.ui.borrow().is_release
        };
        let checked = std::array::from_fn(|_| Rc::new(Cell::new(false)));
        let visible = std::array::from_fn(|_| Cell::new(true));
        let policy = Rc::new(Self {
            context,
            checked,
            visible,
            long_enabled: Cell::new(true),
            is_release,
        });
        for key in KEYS {
            policy.checked[key.index()].set(policy.context.params.boolean(key.param())?);
        }
        if !policy.context.big {
            for key in [Key::Joystick, Key::Longitudinal, Key::Alpha] {
                policy.visible[key.index()].set(!is_release);
            }
        }
        let debug = policy.checked[Key::Debug.index()].get();
        if policy.context.big {
            policy.context.params.put_bool(Key::Debug.param(), debug)?;
        }
        if policy.context.big || debug {
            policy.debug(debug);
        }
        let weak = Rc::downgrade(&policy);
        let actions = policy.context.actions.clone();
        policy.context.listen(
            Event::Offroad,
            Callback::new(move |()| {
                if let Some(policy) = weak.upgrade() {
                    if let Err(error) = policy.refresh() {
                        actions.push(Action::Failure(error));
                    }
                }
            }),
        );
        Ok(policy)
    }
    fn can_toggle_joystick(&self) -> bool {
        if !self.context.ui.borrow().started {
            return true;
        }
        if !self.context.big {
            return false;
        }
        let messages = self.context.messages.borrow();
        let Ok(topic) = messages.state.topic("carState") else {
            return true;
        };
        if topic.receive_frame == 0 {
            return true;
        }
        crate::state::messages::car_state(&messages.state)
            .is_ok_and(|cs| cs.get_standstill() || f64::from(cs.get_v_ego()).abs() < 0.3)
    }
    pub fn enabled(&self, key: Key) -> bool {
        match key {
            Key::Adb => !self.context.ui.borrow().started,
            Key::Joystick => self.can_toggle_joystick(),
            Key::Longitudinal => self.long_enabled.get(),
            Key::Alpha => !self.context.ui.borrow().engaged,
            Key::Ssh | Key::Debug | Key::LanePosition => true,
        }
    }
    pub fn refresh(&self) -> Result<(), crate::Error> {
        self.context.refresh_params()?;
        if self.context.big {
            for key in [Key::Joystick, Key::Longitudinal, Key::Alpha] {
                self.visible[key.index()].set(!self.is_release);
            }
        }
        let ui = self.context.ui.borrow();
        if let Some(car) = ui.slow.car {
            let alpha = car.alpha_longitudinal_available && !self.is_release;
            self.visible[Key::Alpha.index()].set(alpha);
            if !alpha && (self.context.big || self.is_release) {
                self.context.params.remove(Key::Alpha.param())?;
            }
            let enabled = ui.slow.has_longitudinal_control && !ui.started;
            self.long_enabled.set(enabled);
            if !enabled {
                self.checked[Key::Longitudinal.index()].set(false);
                self.context
                    .params
                    .put_bool(Key::Longitudinal.param(), false)?;
            }
        } else {
            self.long_enabled.set(false);
            self.visible[Key::Alpha.index()].set(false);
        }
        drop(ui);
        for key in KEYS {
            self.checked[key.index()].set(self.context.params.boolean(key.param())?);
        }
        Ok(())
    }
    fn debug(&self, value: bool) {
        self.context.actions.push(Action::ShowTouches(value));
        self.context.actions.push(Action::ShowFps(value));
    }
    pub fn callback(policy: &Rc<Self>, key: Key) -> Callback<bool> {
        let weak = Rc::downgrade(policy);
        Callback::new(move |value| {
            if let Some(policy) = weak.upgrade() {
                if let Err(error) = policy.toggle(key, value) {
                    policy.context.actions.push(Action::Failure(error));
                }
            }
        })
    }
    fn toggle(self: &Rc<Self>, key: Key, value: bool) -> Result<(), crate::Error> {
        self.checked[key.index()].set(value);
        match key {
            Key::Adb | Key::Ssh | Key::LanePosition => {
                self.context.params.put_bool(key.param(), value)?
            }
            Key::Debug => {
                if self.context.big {
                    self.context.params.put_bool(key.param(), value)?;
                    self.debug(value);
                } else {
                    self.debug(value);
                    self.context.params.put_bool(key.param(), value)?;
                }
            }
            Key::Joystick | Key::Longitudinal => {
                let other = match key {
                    Key::Joystick => Key::Longitudinal,
                    Key::Longitudinal => Key::Joystick,
                    Key::Adb | Key::Ssh | Key::Alpha | Key::Debug | Key::LanePosition => {
                        return Err(crate::Error::Contract(
                            "invalid developer toggle counterpart",
                        ))
                    }
                };
                self.context.params.put_bool(key.param(), value)?;
                self.context.params.put_bool(other.param(), false)?;
                self.checked[other.index()].set(false);
                if !self.context.big && matches!(key, Key::Longitudinal) {
                    self.context.params.put_bool("OnroadCycleRequested", true)?;
                }
            }
            Key::Alpha => {
                if value && self.context.big {
                    let weak = Rc::downgrade(self);
                    let callback = Callback::new(move |result| {
                        if let Some(policy) = weak.upgrade() {
                            let result = (|| -> Result<(), crate::Error> {
                                if result == DialogResult::Confirm {
                                    policy.context.params.put_bool(Key::Alpha.param(), true)?;
                                    policy
                                        .context
                                        .params
                                        .put_bool("OnroadCycleRequested", true)?;
                                    policy.refresh()?;
                                } else {
                                    policy.checked[Key::Alpha.index()].set(false);
                                }
                                Ok(())
                            })();
                            if let Err(error) = result {
                                policy.context.actions.push(Action::Failure(error));
                            }
                        }
                    });
                    self.context.actions.push(Action::Confirm(Confirmation {
                        text: format!(
                            "<h1>{}</h1><br><p>{}</p>",
                            self.context.tr("openpilot Longitudinal Control (Alpha)"),
                            self.context.tr(super::copy::ALPHA)
                        ),
                        confirm: self.context.tr("Enable"),
                        cancel: self.context.tr("Cancel"),
                        rich: true,
                        callback,
                    }));
                } else {
                    self.context.params.put_bool(key.param(), value)?;
                    self.context.params.put_bool("OnroadCycleRequested", true)?;
                    self.refresh()?;
                }
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_cover_every_slot_once_with_distinct_params() {
        let indices: Vec<usize> = KEYS.iter().map(|key| key.index()).collect();
        assert_eq!(indices, (0..KEYS.len()).collect::<Vec<_>>());
        let mut params: Vec<&str> = KEYS.iter().map(|key| key.param()).collect();
        params.sort_unstable();
        params.dedup();
        assert_eq!(params.len(), KEYS.len());
        assert_eq!(Key::LanePosition.param(), "ShowLanePosition");
    }

    fn test_context(tmp: &tempfile::TempDir, big: bool, is_release: bool) -> Context {
        use crate::{
            context::{Actions, PrimeStatus, Translations},
            device::{Config as DeviceConfig, Device},
            params::store::Store,
            state::{messages, ModelStatus, UiState},
        };
        use openpilot_messaging::runtime::SubMaster;
        use openpilot_ui_framework::multilang::Multilang;
        use std::{cell::RefCell, path::PathBuf, sync::Arc};

        let params = Rc::new(Store::new(
            openpilot_params::Params::open(tmp.path(), "params").unwrap(),
        ));
        params.put_bool("IsReleaseBranch", is_release).unwrap();
        let memory = Rc::new(Store::new(
            openpilot_params::Params::open(tmp.path(), "memory").unwrap(),
        ));
        let translations_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        Context {
            ui: Rc::new(RefCell::new(
                UiState::new(params.as_ref(), 0.0, ModelStatus::default()).unwrap(),
            )),
            messages: Rc::new(RefCell::new(
                SubMaster::detached(&messages::services(big), Default::default()).unwrap(),
            )),
            device: Rc::new(RefCell::new(Device::new(DeviceConfig {
                big,
                pc: false,
                mici: !big,
                target_fps: 20,
            }))),
            params,
            memory,
            translations: Translations::new(
                Multilang::new(&translations_root, Some("en")).unwrap(),
            ),
            prime: Arc::new(PrimeStatus::default()),
            api: crate::services::Api::new(
                "http://127.0.0.1:1".into(),
                tmp.path().into(),
                tmp.path().into(),
            ),
            poll_gate: Arc::default(),
            actions: Actions::default(),
            big,
            pc: false,
            device_type: if big { "tici".into() } else { "mici".into() },
            now_monotonic: Rc::new(|| 10.0),
            model_status: Rc::new(|| Ok(ModelStatus::default())),
            now_wall: Rc::new(chrono::Local::now),
            source_root: tmp.path().into(),
            persist_root: tmp.path().into(),
            callbacks: Rc::default(),
        }
    }

    fn car_params_bytes(alpha_available: bool, openpilot_long: bool) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        let mut cp = message.init_root::<openpilot_cereal::car_capnp::car_params::Builder<'_>>();
        cp.set_alpha_longitudinal_available(alpha_available);
        cp.set_openpilot_longitudinal_control(openpilot_long);
        capnp::serialize::write_message_to_words(&message)
    }

    fn push_car_state(context: &Context, now: f64, standstill: bool, v_ego: f32) {
        let mut message = capnp::message::Builder::new_default();
        let mut ev = message.init_root::<openpilot_cereal::log_capnp::event::Builder<'_>>();
        ev.set_valid(true);
        let mut cs = ev.init_car_state();
        cs.set_standstill(standstill);
        cs.set_v_ego(v_ego);
        let bytes = capnp::serialize::write_message_to_words(&message);
        context
            .messages
            .borrow_mut()
            .state
            .update(now, &[bytes])
            .unwrap();
    }

    #[test]
    fn c4_alpha_longitudinal_preserved_on_non_release_and_removed_on_release() {
        // C4 non-release: cached CarParams with alpha unavailable hides toggle but preserves param.
        let tmp = tempfile::tempdir().unwrap();
        let context = test_context(&tmp, false, false);
        context
            .params
            .put("CarParamsPersistent", &car_params_bytes(false, false))
            .unwrap();
        context
            .params
            .put_bool("AlphaLongitudinalEnabled", true)
            .unwrap();
        let policy = Policy::new(context.clone()).unwrap();
        policy.refresh().unwrap();
        assert!(!policy.visible[Key::Alpha.index()].get());
        assert_eq!(
            context
                .params
                .bytes("AlphaLongitudinalEnabled")
                .unwrap()
                .as_deref(),
            Some(b"1".as_slice())
        );
        assert!(policy.checked[Key::Alpha.index()].get());

        // C4 release: removes AlphaLongitudinalEnabled (both unavailable and available CP).
        for alpha_available in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let context = test_context(&tmp, false, true);
            context
                .params
                .put(
                    "CarParamsPersistent",
                    &car_params_bytes(alpha_available, false),
                )
                .unwrap();
            context
                .params
                .put_bool("AlphaLongitudinalEnabled", true)
                .unwrap();
            let policy = Policy::new(context.clone()).unwrap();
            policy.refresh().unwrap();
            assert!(!policy.visible[Key::Alpha.index()].get());
            assert_eq!(
                context.params.bytes("AlphaLongitudinalEnabled").unwrap(),
                None
            );
            assert!(!policy.checked[Key::Alpha.index()].get());
        }

        // C3 non-release: still removes AlphaLongitudinalEnabled when unavailable.
        let tmp = tempfile::tempdir().unwrap();
        let context = test_context(&tmp, true, false);
        context
            .params
            .put("CarParamsPersistent", &car_params_bytes(false, false))
            .unwrap();
        context
            .params
            .put_bool("AlphaLongitudinalEnabled", true)
            .unwrap();
        let policy = Policy::new(context.clone()).unwrap();
        policy.refresh().unwrap();
        assert!(!policy.visible[Key::Alpha.index()].get());
        assert_eq!(
            context.params.bytes("AlphaLongitudinalEnabled").unwrap(),
            None
        );
    }

    #[test]
    fn c3_joystick_enabled_onroad_matches_car_state_and_c4_remains_offroad_only() {
        // C3 (big): allowed offroad, allowed onroad before first carState frame, or when stopped / |vEgo| < 0.3.
        let tmp = tempfile::tempdir().unwrap();
        let context = test_context(&tmp, true, false);
        let policy = Policy::new(context.clone()).unwrap();

        assert!(policy.enabled(Key::Joystick));

        context.ui.borrow_mut().started = true;
        assert!(!policy.enabled(Key::Adb));
        assert!(policy.enabled(Key::Joystick));

        // Advance past frame 0 without receiving carState -> receive_frame is still 0.
        context
            .messages
            .borrow_mut()
            .state
            .update(9.95, &[])
            .unwrap();
        assert!(policy.enabled(Key::Joystick));

        // Moving with standstill=false -> blocked.
        push_car_state(&context, 10.0, false, 5.0);
        assert!(!policy.enabled(Key::Joystick));

        // Standstill=true -> allowed even if vEgo >= 0.3.
        push_car_state(&context, 10.1, true, 5.0);
        assert!(policy.enabled(Key::Joystick));
        assert!(!policy.enabled(Key::Adb));

        // |vEgo| < 0.3 -> allowed; |vEgo| >= 0.3 with standstill=false -> blocked.
        push_car_state(&context, 10.2, false, 0.29);
        assert!(policy.enabled(Key::Joystick));
        push_car_state(&context, 10.3, false, -0.29);
        assert!(policy.enabled(Key::Joystick));
        push_car_state(&context, 10.4, false, 0.3);
        assert!(!policy.enabled(Key::Joystick));
        push_car_state(&context, 10.5, false, -0.3);
        assert!(!policy.enabled(Key::Joystick));

        // Returning offroad re-enables Joystick regardless of last moving carState.
        context.ui.borrow_mut().started = false;
        assert!(policy.enabled(Key::Joystick));

        // C4 (!big): always offroad-only, even with no carState or at standstill.
        let tmp = tempfile::tempdir().unwrap();
        let context = test_context(&tmp, false, false);
        let policy = Policy::new(context.clone()).unwrap();
        assert!(policy.enabled(Key::Joystick));
        context.ui.borrow_mut().started = true;
        assert!(!policy.enabled(Key::Joystick));
        context
            .messages
            .borrow_mut()
            .state
            .update(9.95, &[])
            .unwrap();
        push_car_state(&context, 10.0, true, 0.0);
        assert!(!policy.enabled(Key::Joystick));
    }
}
