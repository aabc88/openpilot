//! Display-only trip summary and surface/screen fade state.
//! Port of `openpilot/selfdrive/ui/offroad_presentation.py` (MIT).

pub const FADE_DURATION: f64 = 0.55;
pub const SCREEN_WAKE_FADE_DURATION: f64 = 0.85;
pub const SCREEN_SLEEP_FADE_DURATION: f64 = 2.0;
pub const TRIP_SUMMARY_DISPLAY_SECONDS: f64 = 10.0 * 60.0;

pub fn smoothstep(progress: f64) -> f64 {
    let progress = progress.clamp(0.0, 1.0);
    progress * progress * (3.0 - 2.0 * progress)
}

#[derive(Clone, Debug, Default)]
pub struct TripSummary {
    pub distance_m: f64,
    pub duration_s: f64,
    pub expires_at: f64,
    pub started_at: Option<f64>,
    pub last_sample: Option<f64>,
}

impl TripSummary {
    pub fn start(&mut self, now: f64) {
        self.distance_m = 0.0;
        self.duration_s = 0.0;
        self.expires_at = 0.0;
        self.started_at = Some(now);
        self.last_sample = Some(now);
    }

    pub fn sample(&mut self, now: f64, speed: Option<f64>) {
        let Some(started_at) = self.started_at else {
            return;
        };
        let dt = self.last_sample.map_or(0.0, |last| now - last);
        self.last_sample = Some(now);
        self.duration_s = (now - started_at).max(0.0);
        // Do not fill a missing-data/render stall with the last known speed.
        if dt > 0.0 && dt <= 1.0 {
            if let Some(speed) = speed.filter(|value| value.is_finite()) {
                self.distance_m += speed.max(0.0) * dt;
            }
        }
    }

    pub fn finish(&mut self, now: f64) {
        if self.started_at.is_some() {
            self.sample(now, None);
            self.expires_at = now + TRIP_SUMMARY_DISPLAY_SECONDS;
        }
        self.started_at = None;
        self.last_sample = None;
    }

    pub fn visible(&self, now: f64) -> bool {
        now < self.expires_at
    }

    pub fn distance_text(&self) -> String {
        format!("{:.1}km", self.distance_m / 1000.0)
    }

    pub fn duration_text(&self) -> String {
        let minutes = ((self.duration_s / 60.0).round_ties_even() as i64).max(1);
        if minutes >= 60 {
            format!("{}시간 {}분", minutes / 60, minutes % 60)
        } else {
            format!("{minutes}분")
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    #[default]
    Offroad,
    Onroad,
    Plot,
}

#[derive(Clone, Debug)]
pub struct SurfaceFade {
    pub source: Surface,
    pub target: Surface,
    pub start_time: Option<f64>,
}

impl Default for SurfaceFade {
    fn default() -> Self {
        Self::new(Surface::Offroad)
    }
}

impl SurfaceFade {
    pub fn new(surface: Surface) -> Self {
        Self {
            source: surface,
            target: surface,
            start_time: None,
        }
    }

    pub fn is_fading(&self) -> bool {
        self.start_time.is_some()
    }

    pub fn change(&mut self, surface: Surface, now: f64, instant: bool) {
        let (current, _) = self.state(now);
        if instant {
            self.source = surface;
            self.target = surface;
            self.start_time = None;
        } else if surface != self.target {
            self.source = current;
            self.target = surface;
            self.start_time = Some(now);
        }
    }

    pub fn state(&mut self, now: f64) -> (Surface, f64) {
        let Some(start_time) = self.start_time else {
            return (self.target, 0.0);
        };
        let progress = ((now - start_time) / FADE_DURATION).max(0.0);
        if progress >= 1.0 {
            self.source = self.target;
            self.start_time = None;
            return (self.target, 0.0);
        }
        let surface = if progress < 0.5 {
            self.source
        } else {
            self.target
        };
        let alpha = smoothstep(if progress < 0.5 {
            2.0 * progress
        } else {
            2.0 * (1.0 - progress)
        });
        (surface, alpha)
    }
}

#[derive(Clone, Debug)]
pub struct ScreenFade {
    pub was_awake: bool,
    pub wake_time: Option<f64>,
}

impl Default for ScreenFade {
    fn default() -> Self {
        Self {
            was_awake: true,
            wake_time: None,
        }
    }
}

impl ScreenFade {
    pub fn alpha(
        &mut self,
        now: f64,
        awake: bool,
        offroad: bool,
        sleep_at: f64,
        enabled: bool,
    ) -> f64 {
        if awake && !self.was_awake && offroad {
            self.wake_time = Some(now);
        }
        self.was_awake = awake;
        if !enabled || !offroad {
            self.wake_time = None;
            return 0.0;
        }
        let mut wake = 0.0;
        if let Some(wake_time) = self.wake_time {
            wake = 1.0 - smoothstep((now - wake_time) / SCREEN_WAKE_FADE_DURATION);
            if wake == 0.0 {
                self.wake_time = None;
            }
        }
        let sleep = if sleep_at > 0.0 {
            smoothstep(1.0 - (sleep_at - now) / SCREEN_SLEEP_FADE_DURATION)
        } else {
            0.0
        };
        wake.max(sleep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trip_summary_formats_distance_duration_and_expires_after_ten_minutes() {
        let mut trip = TripSummary::default();
        assert!(!trip.visible(0.0));

        trip.start(100.0);
        // 1 second at 20 m/s -> 20 m.
        trip.sample(101.0, Some(20.0));
        // Stall (> 1s dt) does not integrate speed.
        trip.sample(105.0, Some(30.0));
        // NaN / negative speeds are ignored.
        trip.sample(105.5, Some(f64::NAN));
        trip.sample(106.0, Some(-10.0));
        // Add 2380 m in 1s chunks (238 steps x 10 m/s) -> total 2.4 km.
        for i in 1..=238 {
            trip.sample(106.0 + f64::from(i), Some(10.0));
        }
        trip.finish(344.0);

        assert_eq!(trip.distance_text(), "2.4km");
        // Duration: 244s = 4.067 min -> rounds to 4분.
        assert_eq!(trip.duration_text(), "4분");
        assert!(trip.visible(344.0));
        assert!(trip.visible(344.0 + 599.9));
        assert!(!trip.visible(344.0 + 600.0));

        // Short drive floors to 1분.
        let mut short = TripSummary::default();
        short.start(10.0);
        short.finish(15.0);
        assert_eq!(short.duration_text(), "1분");

        // Long drive formats hours and minutes.
        let mut long = TripSummary::default();
        long.start(0.0);
        long.finish(75.0 * 60.0);
        assert_eq!(long.duration_text(), "1시간 15분");
    }

    #[test]
    fn surface_fade_transitions_through_black_midpoint_and_clears_touch_lock() {
        let mut fade = SurfaceFade::new(Surface::Offroad);
        assert!(!fade.is_fading());
        assert_eq!(fade.state(10.0), (Surface::Offroad, 0.0));

        fade.change(Surface::Onroad, 10.0, false);
        assert!(fade.is_fading());
        let (surface, alpha) = fade.state(10.0 + FADE_DURATION * 0.25);
        assert_eq!(surface, Surface::Offroad);
        assert!((alpha - 0.5).abs() < 1e-6);

        // Midpoint switches surface at full black (alpha == 1.0).
        let (surface, alpha) = fade.state(10.0 + FADE_DURATION * 0.5);
        assert_eq!(surface, Surface::Onroad);
        assert!((alpha - 1.0).abs() < 1e-6);

        // Complete at >= FADE_DURATION -> touch lock clears.
        let (surface, alpha) = fade.state(10.0 + FADE_DURATION);
        assert_eq!(surface, Surface::Onroad);
        assert_eq!(alpha, 0.0);
        assert!(!fade.is_fading());

        // Instant change jumps directly with no fade or touch lock.
        fade.change(Surface::Plot, 20.0, true);
        assert!(!fade.is_fading());
        assert_eq!(fade.state(20.0), (Surface::Plot, 0.0));
    }

    #[test]
    fn screen_fade_handles_wake_fade_in_and_sleep_fade_out() {
        let mut fade = ScreenFade::default();
        // Awake and far from sleep_at -> alpha == 0.
        assert_eq!(fade.alpha(10.0, true, true, 30.0, true), 0.0);

        // Approaching sleep_at (within 2.0s) ramps alpha from 0 -> 1.
        let half_sleep = fade.alpha(29.0, true, true, 30.0, true);
        assert!((half_sleep - 0.5).abs() < 1e-6);
        assert_eq!(fade.alpha(30.0, true, true, 30.0, true), 1.0);

        // Transition asleep -> awake arms 0.85s wake fade-in.
        fade.was_awake = false;
        assert_eq!(fade.alpha(50.0, true, true, 80.0, true), 1.0);
        let mid_wake = fade.alpha(50.0 + SCREEN_WAKE_FADE_DURATION * 0.5, true, true, 80.0, true);
        assert!((mid_wake - 0.5).abs() < 1e-6);
        assert_eq!(
            fade.alpha(50.0 + SCREEN_WAKE_FADE_DURATION, true, true, 80.0, true),
            0.0
        );

        // Disabled on PC or while onroad always returns 0.
        fade.was_awake = false;
        assert_eq!(fade.alpha(60.0, true, true, 60.0, false), 0.0);
        assert_eq!(fade.alpha(60.0, true, false, 60.0, true), 0.0);
    }
}
