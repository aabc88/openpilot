//! C4 C-to-C recovery. Only the cable owner runs this state machine.
//! Never reset a USB host or disturb a configured or suspended bus.
use crate::gadget::{egpu_present, GADGET};
use std::{fs, io, path::Path};

const USB: &str = "/sys/bus/usb/devices";
const VOTER: &str = "/sys/kernel/debug/pmic-votable/DISABLE_POWER_ROLE_SWITCH";
const MODE: &str = "/sys/devices/platform/soc/a600000.ssusb/mode";
const ORIENTATION: &str = "/sys/class/power_supply/usb/typec_cc_orientation";

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub enum Role {
    Source,
    Sink,
    Empty,
    #[default]
    Other,
}

#[derive(Default, Clone, Copy)]
pub struct Cable {
    pub role: Role,
    pub parked: bool,
    pub busy: bool,
    pub egpu: bool,
    pub jetson: bool,
    pub stalled: bool,
    pub peripheral_off: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Action {
    Hold,
    Retry,
    Release,
    Off,
    Restart,
    Start,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Retry => "retry",
            Self::Release => "release",
            Self::Off => "off",
            Self::Restart => "restart",
            Self::Start => "start",
        }
    }
}

#[derive(Default)]
pub struct Recovery {
    role: Role,
    since: f64,
    cleared: bool,
    held: bool,
    settled: bool,
    retried: bool,
    restarted: bool,
    jetson_since: Option<f64>,
    unattached: Option<f64>,
    next_probe: f64,
    next_start: f64,
}

impl Recovery {
    pub fn step(&mut self, now: f64, c: Cable, mut apply: impl FnMut(Action) -> bool) {
        if self.role != c.role {
            self.role = c.role;
            self.since = now;
            self.jetson_since = None;
            self.unattached = None;
        }
        let elapsed = now - self.since;
        if c.busy {
            self.unattached = None;
            self.jetson_since = None;
            return;
        }
        match c.role {
            Role::Empty if self.held && elapsed >= 5. && c.parked => {
                if apply(Action::Release) {
                    self.held = false;
                    self.since = now;
                }
            }
            Role::Empty if !self.held && elapsed >= 1.5 => {
                *self = Self {
                    role: Role::Empty,
                    since: self.since,
                    cleared: self.cleared,
                    ..Self::default()
                };
            }
            Role::Source if !self.held && elapsed >= 3. => {
                // The probe is rate limited, but every observation can break
                // the continuous Jetson presence required for a retry.
                if !c.jetson || c.egpu {
                    self.jetson_since = None;
                }
                if !self.settled {
                    if c.egpu {
                        self.settled = true;
                    } else if c.parked {
                        self.settled = true;
                        self.held = apply(Action::Hold);
                    }
                } else if !self.retried && now >= self.next_probe {
                    self.next_probe = now + 2.;
                    if !c.jetson || c.egpu {
                        return;
                    }
                    if now - *self.jetson_since.get_or_insert(now) >= 3. && c.parked {
                        self.retried = true;
                        self.held = apply(Action::Retry);
                    }
                }
            }
            Role::Sink => {
                self.settled = false;
                if !c.stalled {
                    self.unattached = None;
                }
                if c.peripheral_off
                    && c.parked
                    && !c.egpu
                    && elapsed >= 3.
                    && now >= self.next_start
                {
                    self.next_start = now + 10.;
                    apply(Action::Start);
                } else if self.held && !self.restarted && now >= self.next_probe {
                    self.next_probe = now + 2.;
                    if c.stalled
                        && now - *self.unattached.get_or_insert(now) >= 12.
                        && c.parked
                        && !c.egpu
                    {
                        self.restarted = true;
                        apply(Action::Restart);
                    }
                }
            }
            _ => {}
        }
    }
    pub fn held(&self) -> bool {
        self.held
    }

    pub fn cleared(&self) -> bool {
        self.cleared
    }

    /// Clear any stale role hold left behind by an owner killed mid-hold,
    /// once no host is attached to the gadget (`port.py`: `if not self.cleared`).
    pub fn clear_stale_hold(
        &mut self,
        host_attached: bool,
        mut apply: impl FnMut(Action) -> bool,
    ) -> bool {
        if self.cleared || host_attached {
            return false;
        }
        self.cleared = true;
        apply(Action::Off)
    }

    /// Release an active role hold on clean shutdown (`port.py`: `Port.off`).
    pub fn release_on_shutdown(&mut self, mut apply: impl FnMut(Action) -> bool) -> bool {
        let released = if self.held { apply(Action::Off) } else { false };
        *self = Self {
            cleared: self.cleared,
            ..Self::default()
        };
        released
    }
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn roles() -> Role {
    let pr = read(openpilot_runtime_core::jetlink_power::POWER_ROLE);
    let dr = read("/sys/class/usbpd/usbpd0/current_dr");
    match (pr.as_str(), dr.as_str()) {
        ("source", "dfp") => Role::Source,
        ("sink", "ufp") => Role::Sink,
        ("none", _) => Role::Empty,
        _ => Role::Other,
    }
}
fn jetson(usb: &Path) -> bool {
    fs::read_dir(usb).into_iter().flatten().flatten().any(|d| {
        !d.file_name().to_string_lossy().contains(':')
            && read(d.path().join("idVendor")) == "0955"
            && read(d.path().join("idProduct")) == "7020"
    })
}

pub fn host_attached() -> bool {
    let udc = read(Path::new(GADGET).join("UDC"));
    if udc.is_empty() || udc.contains('/') {
        return false;
    }
    let state = read(Path::new("/sys/class/udc").join(&udc).join("state"));
    state != "not attached"
}

pub fn observe(parked: bool, connected: bool) -> Cable {
    let role = roles();
    if connected || role == Role::Other {
        return Cable {
            role,
            busy: true,
            ..Default::default()
        };
    }
    let udc = read(Path::new(GADGET).join("UDC"));
    let state = if !udc.is_empty() && !udc.contains('/') {
        read(Path::new("/sys/class/udc").join(&udc).join("state"))
    } else {
        String::new()
    };
    let busy = !udc.is_empty() && state != "not attached";
    if busy || role == Role::Empty {
        return Cable {
            role,
            busy,
            parked,
            ..Default::default()
        };
    }
    let usb = Path::new(USB);
    let egpu = egpu_present(usb).unwrap_or(true);
    let live = role == Role::Sink && matches!(read(ORIENTATION).as_str(), "1" | "2");
    let mode = if live { read(MODE) } else { String::new() };
    Cable {
        role,
        parked,
        busy,
        egpu,
        jetson: role == Role::Source && !egpu && jetson(usb),
        stalled: state == "not attached" && mode == "peripheral",
        peripheral_off: mode == "none",
    }
}

// The parent supplies a short-lived positive park observation. Re-read the
// physical interlocks here after sudo, before changing a fixed sysfs node.
pub fn apply(name: &str, observed: u64) -> io::Result<()> {
    let voter = Path::new(VOTER);
    let valid = || {
        crate::now_ns()
            .checked_sub(observed)
            .is_some_and(|elapsed| elapsed < 250_000_000)
    };
    let c = observe(true, false);
    if !valid() || c.busy || (c.egpu && !matches!(name, "release" | "off")) || roles() != c.role {
        return Err(io::Error::other("USB recovery interlock"));
    }
    match name {
        "release" if c.role == Role::Empty => fs::write(voter.join("force_active"), "0\n"),
        "off" => fs::write(voter.join("force_active"), "0\n"),
        "hold" | "retry" if c.role == Role::Source && (name == "hold" || c.jetson) => {
            fs::write(voter.join("force_val"), "1\n")?;
            fs::write(voter.join("force_active"), "1\n")
        }
        "start" if c.peripheral_off => fs::write(MODE, "peripheral\n"),
        "restart" if c.stalled => {
            fs::write(MODE, "none\n")?;
            if roles() == Role::Sink {
                fs::write(MODE, "peripheral\n")?;
            }
            Ok(())
        }
        _ => Err(io::Error::other("USB roles changed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_requires_continuous_jetson_presence_between_probes() {
        let mut recovery = Recovery::default();
        let source = Cable {
            role: Role::Source,
            parked: true,
            jetson: true,
            ..Default::default()
        };
        let mut actions = Vec::new();
        // The initial hold failed. Observe a disconnect between two 2 s probes.
        for t in [0., 3., 4., 6., 7., 8., 10., 12., 14.] {
            recovery.step(
                t,
                Cable {
                    jetson: t != 7.,
                    ..source
                },
                |a| {
                    actions.push((t, a));
                    a == Action::Retry
                },
            );
        }
        assert_eq!(actions, [(3., Action::Hold), (12., Action::Retry)]);
        assert!(recovery.held());
    }

    #[test]
    fn no_write_without_positive_park_and_no_reset_of_a_live_link() {
        let mut recovery = Recovery::default();
        let source = Cable {
            role: Role::Source,
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut log = |action| {
            actions.push(action);
            true
        };
        recovery.step(0., source, &mut log);
        recovery.step(3., source, &mut log);
        recovery.step(
            4.,
            Cable {
                parked: true,
                busy: true,
                ..source
            },
            &mut log,
        );
        recovery.step(
            6.,
            Cable {
                parked: true,
                ..source
            },
            &mut log,
        );
        let sink = Cable {
            role: Role::Sink,
            parked: true,
            stalled: true,
            ..Default::default()
        };
        recovery.step(8., sink, &mut log);
        recovery.step(20., Cable { busy: true, ..sink }, &mut log);
        recovery.step(22., sink, &mut log);
        recovery.step(32., sink, &mut log);
        assert_eq!(actions, [Action::Hold]);
        let mut attempts = 0;
        for t in [34., 36., 65.] {
            recovery.step(t, sink, |a| {
                assert_eq!(a, Action::Restart);
                attempts += 1;
                false
            });
        }
        assert_eq!(attempts, 1);
    }

    #[test]
    fn unknown_role_egpu_and_unplugged_sink_do_not_request_a_hold() {
        for c in [
            Cable::default(),
            Cable {
                role: Role::Source,
                egpu: true,
                jetson: true,
                ..Default::default()
            },
            Cable {
                role: Role::Sink,
                stalled: true,
                ..Default::default()
            },
        ] {
            let mut recovery = Recovery::default();
            for now in [0., 3., 10., 30.] {
                recovery.step(now, Cable { parked: true, ..c }, |_| {
                    panic!("unexpected USB operation")
                });
            }
        }
    }

    #[test]
    fn startup_clears_stale_hold_only_once_no_host_is_attached() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();

        // While a host is still attached on the gadget, defer stale-hold cleanup.
        assert!(!recovery.clear_stale_hold(true, |a| {
            actions.push(a);
            true
        }));
        assert!(!recovery.cleared());
        assert!(actions.is_empty());

        // Once the host detaches, clear the stale hold exactly once.
        assert!(recovery.clear_stale_hold(false, |a| {
            actions.push(a);
            true
        }));
        assert!(recovery.cleared());
        assert_eq!(actions, [Action::Off]);

        // Subsequent cycles do not re-run cleanup, even after an empty-port reset.
        assert!(!recovery.clear_stale_hold(false, |a| {
            actions.push(a);
            true
        }));
        recovery.step(
            0.,
            Cable {
                role: Role::Empty,
                parked: true,
                ..Default::default()
            },
            |_| panic!("unexpected step action"),
        );
        recovery.step(
            2.,
            Cable {
                role: Role::Empty,
                parked: true,
                ..Default::default()
            },
            |_| panic!("unexpected step action"),
        );
        assert!(recovery.cleared());
        assert!(!recovery.clear_stale_hold(false, |a| {
            actions.push(a);
            true
        }));
        assert_eq!(actions, [Action::Off]);
    }

    #[test]
    fn clean_shutdown_releases_active_hold_and_skips_when_unheld() {
        let mut recovery = Recovery::default();
        let mut actions = Vec::new();
        // No hold active -> shutdown release is a no-op.
        assert!(!recovery.release_on_shutdown(|a| {
            actions.push(a);
            true
        }));
        assert!(actions.is_empty());

        // Establish a hold, then cleanly shut down.
        let source = Cable {
            role: Role::Source,
            parked: true,
            ..Default::default()
        };
        recovery.step(0., source, |_| true);
        recovery.step(3., source, |a| {
            actions.push(a);
            true
        });
        assert!(recovery.held());
        assert!(recovery.release_on_shutdown(|a| {
            actions.push(a);
            true
        }));
        assert!(!recovery.held());
        assert_eq!(actions, [Action::Hold, Action::Off]);

        // Second shutdown call is a no-op.
        assert!(!recovery.release_on_shutdown(|a| {
            actions.push(a);
            true
        }));
        assert_eq!(actions, [Action::Hold, Action::Off]);
    }
}
