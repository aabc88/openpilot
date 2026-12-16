//! `NewUiLeadInfo`: lead relative speed and distance label shared by C4 (mici)
//! and C3 (v10-nui) new UI (`openpilot/selfdrive/ui/lead_info.py`). Display only.
use num_traits::ToPrimitive;

pub const INFO_FULL_KPH: f64 = 20.0;
pub const INFO_NEUTRAL_KPH: f64 = 1.0;
pub const INFO_NEUTRAL: (u8, u8, u8) = (235, 238, 240);
pub const INFO_GREEN_SOFT: (u8, u8, u8) = (190, 240, 205);
pub const INFO_GREEN: (u8, u8, u8) = (40, 255, 110);
pub const INFO_AMBER: (u8, u8, u8) = (255, 175, 60);
pub const INFO_RED: (u8, u8, u8) = (255, 55, 55);
pub const SPEED_TAU: f64 = 0.30;

/// The lead's relative speed (lead minus ego, m/s) and distance (m).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeadInfo {
    pub d_rel: f64,
    pub v_rel: f64,
    pub metric: bool,
}

impl LeadInfo {
    pub const fn new(d_rel: f64, v_rel: f64, metric: bool) -> Self {
        Self {
            d_rel,
            v_rel,
            metric,
        }
    }
}

pub(crate) fn round_byte(value: f64) -> u8 {
    value
        .round_ties_even()
        .clamp(0.0, 255.0)
        .to_u8()
        .unwrap_or(0)
}

fn blend(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let mix = |x: u8, y: u8| round_byte(f64::from(x) + (f64::from(y) - f64::from(x)) * t);
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// White near 0; pulling away turns a brighter green, closing in turns amber
/// then red (full at 20 km/h).
pub fn lead_info_color(v_rel_kph: f64) -> (u8, u8, u8) {
    if !v_rel_kph.is_finite() || v_rel_kph.abs() <= INFO_NEUTRAL_KPH {
        return INFO_NEUTRAL;
    }
    let t = ((v_rel_kph.abs() - INFO_NEUTRAL_KPH) / (INFO_FULL_KPH - INFO_NEUTRAL_KPH)).min(1.0);
    if v_rel_kph > 0.0 {
        blend(INFO_GREEN_SOFT, INFO_GREEN, t)
    } else if t < 0.5 {
        blend(INFO_NEUTRAL, INFO_AMBER, t * 2.0)
    } else {
        blend(INFO_AMBER, INFO_RED, t * 2.0 - 1.0)
    }
}

pub fn lead_speed_text(v_rel: f64, metric: bool) -> String {
    let scale = if metric { 3.6 } else { 2.2369363 };
    let value = (v_rel * scale).round_ties_even().to_i64().unwrap_or(0);
    let sign = if value > 0 { "+" } else { "" };
    let unit = if metric { " km/h" } else { " mph" };
    format!("{sign}{value}{unit}")
}

pub fn lead_info_text(info: LeadInfo, v_rel_shown: f64) -> (String, String) {
    let distance = if info.metric {
        info.d_rel
    } else {
        info.d_rel * 3.28084
    };
    let distance_text = if info.metric && distance < 10.0 {
        format!("{distance:.1} m")
    } else {
        let rounded = distance.round_ties_even().to_i64().unwrap_or(0);
        let unit = if info.metric { " m" } else { " ft" };
        format!("{rounded}{unit}")
    };
    (lead_speed_text(v_rel_shown, info.metric), distance_text)
}

/// Time-based smoothing of the shown relative speed; restarts for a different
/// radar car or after a gap.
#[derive(Clone, Debug, Default)]
pub struct RelSpeedFilter {
    pub value: Option<f64>,
    track: Option<i32>,
    time: Option<f64>,
}

impl RelSpeedFilter {
    pub const GAP_S: f64 = 0.5;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.value = None;
        self.track = None;
        self.time = None;
    }

    pub fn update(&mut self, v_rel: f64, track_id: i32, now: f64) -> Option<f64> {
        if !v_rel.is_finite() || !now.is_finite() {
            self.reset();
            return None;
        }
        let dt = self.time.map(|previous| now - previous);
        let new_car = self
            .track
            .is_some_and(|previous| track_id >= 0 && previous >= 0 && track_id != previous);
        let next = match (self.value, dt) {
            (Some(current), Some(dt)) if !new_car && (0.0..=Self::GAP_S).contains(&dt) => {
                current + (1.0 - (-dt / SPEED_TAU).exp()) * (v_rel - current)
            }
            _ => v_rel,
        };
        self.value = Some(next);
        self.track = Some(track_id);
        self.time = Some(now);
        self.value
    }
}
