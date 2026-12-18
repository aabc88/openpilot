//! The driver's cancel of a fork (highway exit) lane change.
//!
//! Matches `ssikssik_serv.py` (`atc_paused`): while armed inside a fork window,
//! opposing driver steering torque latches cancellation on the first frame and
//! holds it for the remainder of the fork until leaving the fork window.
//!
//! Plain std only: the desire replay tool includes this file by path.

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct ForkCancel {
    pub paused: bool,
}

impl ForkCancel {
    /// `armed`: a fork lane change is due (inside its start distance, not
    /// past the fork). `left`: the fork is to the left. `pressed`/`torque`
    /// from carState, torque > 0 to the left. Returns whether it is cancelled.
    pub fn update(
        &mut self,
        _now: f64,
        armed: bool,
        left: bool,
        pressed: bool,
        torque: f64,
    ) -> bool {
        if !armed {
            self.paused = false;
            return false;
        }
        if !self.paused && pressed && if left { torque < 0. } else { torque > 0. } {
            self.paused = true;
        }
        self.paused
    }
}

#[cfg(test)]
mod tests {
    use super::ForkCancel;

    #[test]
    fn opposing_torque_cancels_on_first_frame_for_right_and_left_forks() {
        let mut right = ForkCancel::default();
        assert!(right.update(0., true, false, true, 0.5));
        assert!(right.paused);

        let mut left = ForkCancel::default();
        assert!(left.update(0., true, true, true, -0.5));
        assert!(left.paused);
    }

    #[test]
    fn cancel_stays_latched_for_remainder_of_fork_after_release() {
        let mut c = ForkCancel::default();
        assert!(c.update(0., true, false, true, 0.5));
        // Releasing the wheel for > 3 s does not re-arm the cancelled fork.
        assert!(c.update(1.0, true, false, false, 0.));
        assert!(c.update(5.0, true, false, false, 0.));
        assert!(c.update(20.0, true, false, false, 0.));
        assert!(c.paused);
    }

    #[test]
    fn neutral_unpressed_or_same_side_torque_never_cancels() {
        let mut c = ForkCancel::default();
        assert!(!c.update(0., true, false, false, 0.5));
        assert!(!c.update(0.1, true, false, true, 0.));
        assert!(!c.update(0.2, true, false, true, -0.5));
        assert!(!c.update(0.3, true, true, true, 0.5));
        assert!(!c.update(0.4, true, true, false, -0.5));
        assert!(!c.paused);
    }

    #[test]
    fn leaving_the_fork_window_clears_it() {
        let mut c = ForkCancel::default();
        assert!(c.update(0., true, false, true, 0.5));
        assert!(!c.update(0.1, false, false, true, 0.5));
        assert_eq!(c, ForkCancel::default());
    }
}
