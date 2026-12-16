//! Pure presence-hold and offroad dormancy state machines for `jetlinkd-rs`.
//! Matches `jetlink_repo/jetlink/comma/gadget.py` (`PRESENCE_HOLD`) and
//! `jetlink_repo/jetlink/comma/owner.py` (`DORMANT_HOLD`, `server_sleeps`).
use serde_json::Value;
use std::{fs, io::ErrorKind, path::Path};

/// How long a transient `device_attached()` drop is bridged before gadget teardown
/// (USB3 link recovery passing through "addressed", `gadget.py:188`).
pub const PRESENCE_HOLD_S: f64 = 5.0;

/// Hold USB for five idle minutes after parking before releasing the gadget so
/// the Jetson can suspend (`owner.py:59`).
pub const DORMANT_HOLD_S: f64 = 300.0;

/// Marker file recording this owner's PID while the gadget is intentionally
/// released for offroad dormancy (`gadget.py:160`).
pub const DORMANT_PATH: &str = "/dev/shm/jetlink-dormant";

/// Power-off request written by hardwared (`gadget.py:162`).
pub const SHUTDOWN_REQUEST_PATH: &str = "/dev/shm/jetlink-shutdown";

/// Bridges brief physical detach glitches for up to `PRESENCE_HOLD_S`.
#[derive(Clone, Debug, Default)]
pub struct PresenceHold {
    last_attached_at: Option<f64>,
}

impl PresenceHold {
    pub fn observe(&mut self, now: f64, attached: bool) -> bool {
        if attached {
            self.last_attached_at = Some(now);
            return true;
        }
        if let Some(last) = self.last_attached_at {
            if now >= last && (now - last) < PRESENCE_HOLD_S {
                return true;
            }
            self.last_attached_at = None;
        }
        false
    }

    pub fn clear(&mut self) {
        self.last_attached_at = None;
    }
}

/// Does the far end suspend when the gadget disappears, by its hello's
/// `sleep_after`? Missing/unknown/invalid values default to `true` (`owner.py:119-128`).
pub fn server_sleeps(value: Option<&Value>) -> bool {
    let Some(value) = value else {
        return true;
    };
    if value.is_null() {
        return true;
    }
    if let Some(number) = value.as_f64() {
        return number > 0.0;
    }
    if let Some(flag) = value.as_bool() {
        return flag;
    }
    if let Some(text) = value.as_str() {
        return text.trim().parse::<f64>().map_or(true, |n| n > 0.0);
    }
    true
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DormancyInput<'a> {
    pub offroad: bool,
    pub in_park: bool,
    pub ios_composite: bool,
    pub server_sleeps: bool,
    pub active_client: bool,
    pub shutdown_requested: bool,
    pub model_selection: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DormancyAction {
    None,
    GoDormant,
    Wake,
}

#[derive(Clone, Debug, Default)]
pub struct Dormancy {
    was_offroad: bool,
    idle_since: Option<f64>,
    dormant: bool,
    last_model: Option<String>,
}

impl Dormancy {
    pub fn is_dormant(&self) -> bool {
        self.dormant
    }

    pub fn step(&mut self, now: f64, input: DormancyInput<'_>) -> DormancyAction {
        let model_changed = match (&self.last_model, input.model_selection) {
            (Some(previous), Some(current)) => previous != current,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if let Some(current) = input.model_selection {
            if self.last_model.as_deref() != Some(current) {
                self.last_model = Some(current.to_owned());
            }
        } else {
            self.last_model = None;
        }

        let must_stay_awake = !input.offroad
            || input.in_park
            || input.ios_composite
            || !input.server_sleeps
            || input.active_client
            || input.shutdown_requested
            || model_changed;

        if must_stay_awake {
            self.was_offroad = input.offroad;
            self.idle_since = Some(now);
            if self.dormant {
                self.dormant = false;
                return DormancyAction::Wake;
            }
            return DormancyAction::None;
        }

        // Time spent onroad without a USB borrower must not shorten the offroad hold.
        if !self.was_offroad {
            self.was_offroad = true;
            self.idle_since = Some(now);
            return DormancyAction::None;
        }

        if self.dormant {
            return DormancyAction::None;
        }

        let since = *self.idle_since.get_or_insert(now);
        if now >= since && (now - since) >= DORMANT_HOLD_S {
            self.dormant = true;
            DormancyAction::GoDormant
        } else {
            DormancyAction::None
        }
    }
}

pub fn set_dormant_marker(path: &Path, on: bool) {
    if on {
        let pid = std::process::id().to_string();
        if let Err(error) = fs::write(path, pid) {
            eprintln!("jetlink: could not write dormant marker {}: {error}", path.display());
        }
    } else if let Err(error) = fs::remove_file(path) {
        if error.kind() != ErrorKind::NotFound {
            eprintln!("jetlink: could not remove dormant marker {}: {error}", path.display());
        }
    }
}

pub fn shutdown_requested(path: &Path) -> bool {
    path.exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn presence_hold_bridges_transient_drop_and_expires_at_five_seconds() {
        let mut hold = PresenceHold::default();
        assert!(!hold.observe(10.0, false));
        assert!(hold.observe(10.0, true));
        assert!(hold.observe(12.5, false));
        assert!(hold.observe(14.99, false));
        // Re-attaching refreshes the hold window.
        assert!(hold.observe(15.0, true));
        assert!(hold.observe(19.9, false));
        // At 5.0 s elapsed since last attached, presence expires.
        assert!(!hold.observe(20.0, false));
        assert!(!hold.observe(20.5, false));
        // Clearing drops any active hold immediately.
        assert!(hold.observe(30.0, true));
        hold.clear();
        assert!(!hold.observe(30.1, false));
        // Backwards clock sample fails closed.
        assert!(hold.observe(40.0, true));
        assert!(!hold.observe(39.0, false));
    }

    #[test]
    fn server_sleeps_matches_owner_policy() {
        assert!(server_sleeps(None));
        assert!(server_sleeps(Some(&Value::Null)));
        assert!(server_sleeps(Some(&json!(300))));
        assert!(server_sleeps(Some(&json!(1.0))));
        assert!(server_sleeps(Some(&json!("60"))));
        assert!(server_sleeps(Some(&json!("invalid"))));
        assert!(server_sleeps(Some(&json!(true))));
        assert!(!server_sleeps(Some(&json!(0))));
        assert!(!server_sleeps(Some(&json!(0.0))));
        assert!(!server_sleeps(Some(&json!(-5))));
        assert!(!server_sleeps(Some(&json!("0"))));
        assert!(!server_sleeps(Some(&json!(false))));
    }

    #[test]
    fn dormancy_holds_300s_offroad_and_wakes_on_onroad_model_change_or_shutdown() {
        let mut dormancy = Dormancy::default();
        let base = DormancyInput {
            offroad: true,
            in_park: false,
            ios_composite: false,
            server_sleeps: true,
            active_client: false,
            shutdown_requested: false,
            model_selection: Some("sha-a"),
        };

        // Start onroad for 500 s; entering offroad must start a fresh 300 s timer.
        assert_eq!(
            dormancy.step(
                0.0,
                DormancyInput {
                    offroad: false,
                    ..base
                }
            ),
            DormancyAction::None
        );
        assert_eq!(
            dormancy.step(
                500.0,
                DormancyInput {
                    offroad: false,
                    ..base
                }
            ),
            DormancyAction::None
        );
        assert_eq!(dormancy.step(501.0, base.clone()), DormancyAction::None);
        assert_eq!(dormancy.step(800.9, base.clone()), DormancyAction::None);
        assert!(!dormancy.is_dormant());
        assert_eq!(
            dormancy.step(801.0, base.clone()),
            DormancyAction::GoDormant
        );
        assert!(dormancy.is_dormant());
        // Staying idle while dormant emits None.
        assert_eq!(dormancy.step(850.0, base.clone()), DormancyAction::None);

        // Going onroad wakes immediately.
        assert_eq!(
            dormancy.step(
                851.0,
                DormancyInput {
                    offroad: false,
                    ..base
                }
            ),
            DormancyAction::Wake
        );
        assert!(!dormancy.is_dormant());

        // Re-enter offroad dormancy, then wake on model selection change.
        assert_eq!(dormancy.step(900.0, base.clone()), DormancyAction::None);
        assert_eq!(
            dormancy.step(1200.0, base.clone()),
            DormancyAction::GoDormant
        );
        assert_eq!(
            dormancy.step(
                1205.0,
                DormancyInput {
                    model_selection: Some("sha-b"),
                    ..base
                }
            ),
            DormancyAction::Wake
        );
        assert!(!dormancy.is_dormant());

        // Re-enter dormancy with sha-b, then wake on shutdown request.
        let base_b = DormancyInput {
            model_selection: Some("sha-b"),
            ..base
        };
        assert_eq!(
            dormancy.step(1505.0, base_b.clone()),
            DormancyAction::GoDormant
        );
        assert_eq!(
            dormancy.step(
                1510.0,
                DormancyInput {
                    shutdown_requested: true,
                    ..base_b
                }
            ),
            DormancyAction::Wake
        );
        assert!(!dormancy.is_dormant());

        // Never goes dormant when sleep_after == 0, iOS composite, in_park, or client active.
        for blocked in [
            DormancyInput {
                server_sleeps: false,
                ..base_b.clone()
            },
            DormancyInput {
                ios_composite: true,
                ..base_b.clone()
            },
            DormancyInput {
                in_park: true,
                ..base_b.clone()
            },
            DormancyInput {
                active_client: true,
                ..base_b.clone()
            },
        ] {
            let mut d = Dormancy::default();
            assert_eq!(d.step(0.0, blocked.clone()), DormancyAction::None);
            assert_eq!(d.step(1000.0, blocked), DormancyAction::None);
            assert!(!d.is_dormant());
        }
    }

    #[test]
    fn dormant_marker_writes_pid_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("jetlink-dormant");
        let shutdown = dir.path().join("jetlink-shutdown");
        assert!(!marker.exists());
        assert!(!shutdown_requested(&shutdown));

        set_dormant_marker(&marker, true);
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            std::process::id().to_string()
        );
        set_dormant_marker(&marker, false);
        assert!(!marker.exists());
        // Removing a missing marker is a no-op.
        set_dormant_marker(&marker, false);

        fs::write(&shutdown, "{}").unwrap();
        assert!(shutdown_requested(&shutdown));
    }
}
