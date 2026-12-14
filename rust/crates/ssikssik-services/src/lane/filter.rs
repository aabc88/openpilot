//! Production C2 gates, asymmetric distance filter, and two-sample display confirmation.
use super::strip::Prediction;
use serde_json::{json, Value};
use std::collections::VecDeque;
const CHANGE_SPEED: f64 = 24. / 3.6;
const GAP: u64 = 300_000_000;
const EXPIRY: u64 = 500_000_000;
const REPEAT: u64 = 400_000_000;
const NAMES: [[&str; 2]; 2] = [["solid", "dashed"], ["white", "yellow"]];

#[derive(Default, Clone, Copy)]
pub struct Input {
    pub stamp: u64,
    pub odo: f64,
    pub speed: f64,
    pub blinker: bool,
    pub changing: bool,
    pub y: [Option<f64>; 2],
    pub probs: [f64; 2],
    pub lead: Option<f32>,
}
impl Input {
    fn maneuver(self) -> bool {
        self.blinker || self.changing
    }
    fn infer_change(self) -> bool {
        self.maneuver() && self.speed >= CHANGE_SPEED
    }
}
#[derive(Default)]
struct Crossing {
    last: Option<f64>,
    nearest: Option<f64>,
}
impl Crossing {
    fn update(&mut self, y: Option<f64>) -> bool {
        let Some(y) = y.filter(|v| v.is_finite()) else {
            *self = Self::default();
            return false;
        };
        let near = self.nearest.unwrap_or(y.abs());
        let crossed = self.last.is_some_and(|v| v * y < 0.) || (near < 1. && y.abs() - near > 1.5);
        self.nearest = Some(near.min(y.abs()));
        if y != 0. {
            self.last = Some(y);
        }
        crossed
    }
}
#[derive(Default)]
struct Display {
    pending: Option<(bool, u64)>,
    shown: Option<(bool, u64)>,
}
impl Display {
    fn update(&mut self, now: u64, stamp: u64, value: Option<(bool, f64)>) {
        self.shown = self
            .shown
            .filter(|&(_, t)| now.checked_sub(t).is_some_and(|dt| dt <= EXPIRY));
        if let Some((v, _)) = value.filter(|&(_, c)| (0.85..=1.).contains(&c)) {
            if now.checked_sub(stamp).is_some_and(|age| age <= EXPIRY)
                && self.shown.is_none_or(|(_, t)| stamp > t)
            {
                if self.shown.is_some_and(|(old, _)| old == v)
                    || self
                        .pending
                        .is_some_and(|(p, t)| p == v && stamp > t && stamp - t <= REPEAT)
                {
                    self.shown = Some((v, stamp));
                    self.pending = None;
                } else if self.pending.is_none_or(|(_, t)| t != stamp) {
                    self.pending = Some((v, stamp));
                }
            }
        }
        self.pending = self
            .pending
            .filter(|&(_, t)| now.saturating_sub(t) <= REPEAT);
    }
}
#[derive(Default)]
struct Window {
    samples: VecDeque<(u64, f64, f64)>,
    state: Option<bool>,
    latch: Option<(bool, f64)>,
    flips: u32,
}
impl Window {
    fn mean(&self, odo: f64, span: f64) -> f64 {
        let mut weight = 0.;
        let mut sum = 0.;
        for &(_, distance, p) in &self.samples {
            if odo - distance <= span {
                let w = (p - 0.5).abs() * 2.;
                weight += w;
                sum += p * w;
            }
        }
        if weight > 0. {
            sum / weight
        } else {
            0.5
        }
    }
    fn update(
        &mut self,
        input: Input,
        prob: Option<f64>,
        color: bool,
        rate: u32,
    ) -> Option<(bool, f64)> {
        let Input { stamp, odo, .. } = input;
        if let Some(p) = prob {
            self.samples.push_back((stamp, odo, p));
        }
        while self
            .samples
            .front()
            .is_some_and(|&(t, d, _)| stamp - t > 3_000_000_000 || odo - d > 8.)
        {
            self.samples.pop_front();
        }
        prob?; // abstentions pause the latch without refreshing the display
        let long = self.mean(odo, 8.);
        let (value, confidence) = if color {
            (long > 0.5, long.max(1. - long))
        } else {
            let short = self.mean(odo, 4.);
            let (kind, m) = if self.state == Some(true) {
                (Some(short >= 0.5), short)
            } else if long > 0.5 {
                (Some(true), long)
            } else if short < 0.5 {
                (Some(false), short)
            } else if self.state == Some(false) {
                (Some(false), long)
            } else {
                (None, 0.5)
            };
            if kind == Some(false) && self.state != Some(false) {
                while self.samples.front().is_some_and(|&(_, d, _)| odo - d > 4.) {
                    self.samples.pop_front();
                }
            }
            self.state = kind;
            (kind.unwrap_or(false), (m - 0.5).abs() * 2.)
        };
        if color && confidence >= 0.9 && self.latch.is_some_and(|(old, _)| old != value) {
            self.flips += 1;
            if self.flips < rate.div_ceil(2) {
                return self.latch;
            }
        }
        self.flips = 0;
        if confidence >= 0.9 {
            self.latch = Some((value, confidence));
        }
        self.latch
    }
}

#[derive(Default)]
struct Side {
    dip: Option<u64>,
    windows: [Window; 2],
    display: [Display; 2],
    seen: [bool; 2],
}
impl Side {
    fn skip(&mut self, input: Input, prob: f64) -> Option<&'static str> {
        if input.infer_change() {
            self.dip = None;
            if !input.changing && !(prob >= 0.3) {
                return Some("lane_prob_dip");
            }
        } else if input.maneuver() {
            return Some("lane_change");
        } else if prob >= 0.25 {
            self.dip = None;
        } else {
            let since = self.dip.get_or_insert(input.stamp);
            *since = (*since).min(input.stamp);
            return Some(if prob >= 0.15 && input.stamp - *since <= 1_000_000_000 {
                "lane_prob_dip"
            } else {
                "not_detected"
            });
        }
        input.lead.filter(|&v| v < 4.).map(|_| "lead_close")
    }
    fn update(
        &mut self,
        input: Input,
        mut pred: Prediction,
        now: u64,
        rate: u32,
        reset: bool,
    ) -> Value {
        if reset {
            self.dip = None;
        }
        let fresh = now.checked_sub(input.stamp).is_some_and(|dt| dt <= EXPIRY);
        if reset
            || matches!(
                pred.reason,
                "lane_change" | "invalid_lane_geometry" | "not_detected"
            )
        {
            self.windows = Default::default();
            if fresh {
                self.display = Default::default();
            }
        }
        if input.infer_change() && matches!(pred.reason, "strip_model" | "unknown") {
            for prob in &mut pred.probabilities {
                *prob = prob.filter(|&p| p.max(1. - p) >= 0.9);
            }
            if pred.probabilities == [None, None] {
                pred.reason = "lane_prob_dip";
            }
        }
        let mut entry = json!({});
        let mut raw = pred.extras;
        raw["reason"] = json!(pred.reason);
        for (i, key) in ["type", "color"].into_iter().enumerate() {
            let prob = pred.probabilities[i];
            let value = self.windows[i].update(input, prob, i == 1, rate);
            raw[key] = json!(value.map_or("unknown", |(v, _)| NAMES[i][v as usize]));
            raw[format!("{key}Confidence")] = json!(value.map_or(0., |(_, c)| c));
            let head = &mut self.display[i];
            head.update(now, input.stamp, value);
            entry[key] = json!(head.shown.map_or("unknown", |(v, _)| NAMES[i][v as usize]));
            entry[format!("{key}AgeNs")] = json!(head.shown.map(|(_, t)| now - t));
            if let (Some((shown, stamp)), Some(p)) = (head.shown, prob) {
                if stamp == input.stamp
                    && p.max(1. - p) >= 0.9
                    && shown == (p > 0.5)
                    && value.is_some_and(|(v, _)| v == shown)
                {
                    self.seen[i] = input.blinker && input.speed >= CHANGE_SPEED;
                }
            }
        }
        entry["raw"] = raw;
        entry
    }
}
#[derive(Default)]
pub struct Tracker {
    sides: [Side; 2],
    crossing: [Crossing; 2],
    last: Option<u64>,
    now: u64,
}
impl Tracker {
    pub fn reset_display(&mut self) {
        for side in &mut self.sides {
            side.display = Default::default();
        }
    }
    pub fn skips(&mut self, input: Input) -> [Option<&'static str>; 2] {
        std::array::from_fn(|i| self.sides[i].skip(input, input.probs[i]))
    }
    pub fn update(
        &mut self,
        input: Input,
        results: [Prediction; 2],
        now: u64,
        rate: u32,
    ) -> [Value; 2] {
        if now < self.now {
            self.reset_display();
        }
        self.now = now;
        if let Some(last) = self.last {
            if input.stamp <= last || input.stamp - last > GAP {
                self.crossing = Default::default();
                for side in &mut self.sides {
                    side.windows = Default::default();
                    if input.stamp <= last {
                        side.seen = [false; 2];
                    }
                }
            }
        }
        self.last = Some(input.stamp);
        let mut crossed = false;
        if input.infer_change() {
            for (c, y) in self.crossing.iter_mut().zip(input.y) {
                crossed |= c.update(y);
            }
            if crossed {
                self.crossing = input.y.map(|y| Crossing {
                    last: y,
                    nearest: y.map(f64::abs),
                });
            }
        } else {
            self.crossing = Default::default();
        }
        let mut results = results.into_iter();
        self.sides.each_mut().map(|side| {
            let slow = input.speed < CHANGE_SPEED && side.seen.contains(&true);
            if slow {
                side.seen = [false; 2];
            }
            side.update(input, results.next().unwrap(), now, rate, crossed || slow)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn model() -> Prediction {
        Prediction {
            reason: "strip_model",
            probabilities: [Some(0.999), Some(0.)],
            extras: json!({}),
        }
    }
    #[test]
    fn independent_expiry_and_crossing() {
        let mut tracker = Tracker::default();
        let mut input = Input {
            speed: 12.,
            y: [Some(-1.8), Some(1.8)],
            blinker: true,
            probs: [1.; 2],
            ..Input::default()
        };
        for i in 1..=5 {
            input.stamp = i * 200_000_000;
            let mut p = model();
            if i >= 3 {
                p.probabilities[0] = None;
            }
            let [side, _] = tracker.update(input, [p, model()], input.stamp, 5);
            assert_eq!(
                side["type"],
                if i == 1 || i == 5 {
                    "unknown"
                } else {
                    "dashed"
                }
            );
            assert_eq!(side["color"], if i == 1 { "unknown" } else { "white" });
        }
        input.y[0] = Some(0.1);
        input.stamp += 200_000_000;
        for side in tracker.update(input, [model(), model()], input.stamp, 5) {
            assert_eq!(side["color"], "unknown");
        }
    }
    #[test]
    fn dips_pause_then_reset_and_lead_only_pauses() {
        let mut side = Side::default();
        let mut frame = Input {
            lead: Some(3.99),
            ..Input::default()
        };
        assert_eq!(side.skip(frame, 0.25), Some("lead_close"));
        assert_eq!(side.skip(frame, 0.15), Some("lane_prob_dip"));
        frame.stamp = 1_000_000_001;
        assert_eq!(side.skip(frame, 0.15), Some("not_detected"));
        frame.blinker = true;
        assert_eq!(side.skip(frame, 1.), Some("lane_change"));
        frame.speed = 10.;
        assert_eq!(side.skip(frame, 0.29), Some("lane_prob_dip"));
        frame.changing = true;
        assert_eq!(side.skip(frame, 0.1), Some("lead_close"));
    }
}
