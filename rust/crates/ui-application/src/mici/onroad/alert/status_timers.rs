//! Display-only clocks for the compact HUD. No events or vehicle commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Parking,
    Hold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Display {
    pub kind: Kind,
    pub seconds: u64,
}

impl Display {
    pub fn text(self) -> String {
        format!("{:02}:{:02}", self.seconds / 60, self.seconds % 60)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Stop {
    pub standstill: bool,
    pub parking_brake: bool,
    pub hold: bool,
    pub cruise_standstill: bool,
}

#[derive(Default)]
pub struct Timers {
    parking_since: Option<f64>,
    hold_since: Option<f64>,
    last_fresh: Option<f64>,
}

impl Timers {
    pub fn update(
        &mut self,
        now: f64,
        sample: Option<Stop>,
        alert: Option<&str>,
        critical: bool,
    ) -> Option<Display> {
        let Some(stop) = sample else {
            // Hide an invalid sample immediately. A brief gap may resume the same stop.
            if !self
                .last_fresh
                .is_some_and(|time| (0.0..=1.0).contains(&(now - time)))
            {
                *self = Self::default();
            }
            return None;
        };
        if !stop.standstill {
            *self = Self::default();
            return None;
        }
        self.last_fresh = Some(now);
        self.parking_since = stop
            .parking_brake
            .then_some(self.parking_since.unwrap_or(now));
        self.hold_since =
            (stop.hold || stop.cruise_standstill).then_some(self.hold_since.unwrap_or(now));

        // Time both signals behind warnings. Never cover critical or unrelated alerts.
        if critical {
            return None;
        }
        let (kind, since) = if self.parking_since.is_some()
            && matches!(
                alert,
                None | Some("parkBrake/noEntry" | "silentParkBrake/noEntry")
            ) {
            (Kind::Parking, self.parking_since?)
        } else if matches!(
            alert,
            Some("resumeRequired/warning" | "brakeHold/warning" | "softHold/warning")
        ) || stop.hold && matches!(alert, None | Some("belowSteerSpeed/warning"))
        {
            (Kind::Hold, self.hold_since?)
        } else {
            return None;
        };
        Some(Display {
            kind,
            seconds: (now - since).max(0.0) as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOLD: Stop = Stop {
        standstill: true,
        parking_brake: false,
        hold: true,
        cruise_standstill: false,
    };

    #[test]
    fn tracks_both_clocks_behind_warnings_and_prioritizes_parking() {
        let mut timers = Timers::default();
        let both = Some(Stop {
            parking_brake: true,
            ..HOLD
        });
        assert_eq!(
            timers.update(0., Some(HOLD), None, false).unwrap().text(),
            "00:00"
        );
        for (alert, critical) in [
            (Some("driverDistracted/warning"), false),
            (Some("parkBrake/userDisable"), false),
            (Some("brakeHold/noEntry"), false),
            (Some(""), false),
            (Some("softHold/warning"), true),
            (None, true),
        ] {
            assert_eq!(timers.update(1., both, alert, critical), None);
        }
        for alert in [
            None,
            Some("parkBrake/noEntry"),
            Some("silentParkBrake/noEntry"),
        ] {
            assert_eq!(
                timers.update(60.9, both, alert, false),
                Some(Display {
                    kind: Kind::Parking,
                    seconds: 59
                })
            );
        }
        for alert in [
            None,
            Some("belowSteerSpeed/warning"),
            Some("brakeHold/warning"),
            Some("softHold/warning"),
        ] {
            let timer = timers.update(60.9, Some(HOLD), alert, false).unwrap();
            assert_eq!(timer.kind, Kind::Hold);
            assert_eq!(timer.text(), "01:00");
        }
        assert_eq!(
            timers
                .update(259200., Some(HOLD), None, false)
                .unwrap()
                .text(),
            "4320:00"
        );
    }

    #[test]
    fn cruise_standstill_alone_needs_a_hold_notice() {
        let mut timers = Timers::default();
        let cruise = Some(Stop {
            hold: false,
            cruise_standstill: true,
            ..HOLD
        });
        for alert in [None, Some("belowSteerSpeed/warning")] {
            assert_eq!(timers.update(10., cruise, alert, false), None);
        }
        let resume = Some("resumeRequired/warning");
        assert_eq!(
            timers.update(12., cruise, resume, false).unwrap().seconds,
            2
        );
        let released = Some(Stop {
            hold: false,
            ..HOLD
        });
        assert_eq!(timers.update(13., released, resume, false), None);
        assert_eq!(
            timers.update(14., Some(HOLD), None, false).unwrap().seconds,
            0
        );
    }

    #[test]
    fn hides_stale_data_and_resets_on_long_gap_motion_or_clock_reversal() {
        let mut timers = Timers::default();
        let hold = Some(HOLD);
        timers.update(10., hold, None, false);
        assert_eq!(timers.update(11., None, None, false), None);
        assert_eq!(timers.update(11.1, hold, None, false).unwrap().seconds, 1);
        for (at, sample) in [(12.2, None), (14., Some(Stop::default())), (11., None)] {
            assert_eq!(timers.update(at, sample, None, false), None);
            assert_eq!(
                timers.update(at + 1., hold, None, false).unwrap().seconds,
                0
            );
        }
    }
}
