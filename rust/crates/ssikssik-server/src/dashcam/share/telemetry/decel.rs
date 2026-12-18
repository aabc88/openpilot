//! The v1 viewer's reason code and target speed, derived solely from logged
//! values. Mirrors _decel_reason and deceleration_display.deceleration_pick.
use super::{finite, state::text, BRAKE, ENABLED, GAS, LONG};
use openpilot_cereal::{
    custom_capnp::carrot_man,
    log_capnp::longitudinal_plan::{self, LongitudinalPlanSource as Source},
};

type Reason = (u8, Option<i32>);

#[derive(Default)]
pub(super) struct Deceleration {
    plan: Option<Plan>,
    desired: f64,
    source: String,
    candidates: Vec<Candidate>,
}

struct Plan {
    source: Option<Source>,
    stop: bool,
    red: bool,
    applied: f64,
}

struct Candidate {
    source: String,
    code: u8,
    cap: f64,
    target: f64,
    distance: f64,
}

fn normalize(value: capnp::text::Reader<'_>) -> String {
    let mut source = text(value, 16).to_ascii_lowercase();
    for suffix in [":n", ":v", ":c"] {
        if source.ends_with(suffix) {
            source.truncate(source.len() - suffix.len());
        }
    }
    source
}

impl Deceleration {
    pub fn plan(&mut self, plan: longitudinal_plan::Reader<'_>) {
        // This schema has no lead2PredecelCut/cutInEarlyCut. As in the
        // Python getattr fallbacks, neither optional reason fires here.
        self.plan = Some(Plan {
            source: plan.get_longitudinal_plan_source().ok(),
            stop: matches!(plan.get_x_state(), 3 | 5 | 6),
            red: plan.get_traffic_state() == 1,
            applied: finite(plan.get_cruise_target()),
        });
    }

    pub fn candidates(&mut self, cm: carrot_man::Reader<'_>) -> capnp::Result<()> {
        self.desired = f64::from(cm.get_desired_speed());
        self.source = normalize(cm.get_desired_source()?);
        self.candidates.clear();
        for c in cm.get_deceleration_candidates()?.iter().take(16) {
            let source = normalize(c.get_source()?);
            let code = match source.as_str() {
                "cam" | "hda" => 10,
                "section" | "hda_section" => 11,
                "bump" | "hda_bump" => 12,
                "police" => 13,
                "school" => 14,
                "atc" | "atc2" | "turn" => 15,
                "route" => 16,
                "vturn" => 17,
                "road" => 18,
                "waze" => 19,
                "model" => 20,
                // Recognized by the display, but v1 has no code for them.
                "hda_curve" | "hda_ramp" | "hda_atc" => 0,
                _ => continue,
            };
            let cap = finite(c.get_speed_kph());
            let target = finite(c.get_target_kph());
            if !(0. < cap && cap <= 250. && (0. ..200.).contains(&target))
                || (target == 0. && cap >= 200.)
            {
                continue;
            }
            let distance = f64::from(c.get_distance_m());
            let distance = if distance.is_finite() && distance >= 0. {
                distance
            } else {
                f64::INFINITY
            };
            self.candidates.push(Candidate {
                source,
                code,
                cap,
                target,
                distance,
            });
        }
        Ok(())
    }

    fn pick(&self, selected: f64, applied: f64) -> Option<Reason> {
        if self.source == "gas"
            || !(0. < selected && selected < 255. && 0. < self.desired && self.desired <= 250.)
        {
            return None;
        }
        let mut best = None;
        for c in &self.candidates {
            let active = c.source == self.source
                && self.desired < selected
                && (c.cap - self.desired).abs() < 1.01
                && (applied - self.desired).abs() <= 1.;
            if matches!(c.code, 16 | 17) && !active {
                continue;
            }
            let pending = (c.target > 0. && c.target < selected) || c.cap < selected;
            let rank = if active {
                0
            } else if pending {
                1
            } else {
                2
            };
            let key = (rank, c.cap, c.distance, c.target);
            if best.is_none_or(|(k, _)| key < k) {
                best = Some((key, c));
            }
        }
        let ((rank, ..), chosen) = best?;
        let complete = chosen.target > 0. && selected <= chosen.target;
        if chosen.code == 0 || (rank != 0 && !complete) {
            return None;
        }
        let target = if chosen.target > 0. {
            chosen.target
        } else {
            chosen.cap
        };
        Some((
            chosen.code,
            (target < 250.).then(|| target.round_ties_even() as i32),
        ))
    }

    pub fn reason(&self, flags: u16, speed: f64, set: f64, selected: f64) -> Reason {
        if flags & (ENABLED | LONG | GAS | BRAKE) != ENABLED | LONG {
            return (0, None);
        }
        if let Some(plan) = &self.plan {
            if plan.stop {
                return (if plan.red { 4 } else { 5 }, Some(0));
            }
            if matches!(
                plan.source,
                Some(Source::Lead0 | Source::Lead1 | Source::Lead2)
            ) {
                return (1, None);
            }
            if let Some(reason) = self.pick(selected, plan.applied) {
                return reason;
            }
            if plan.source == Some(Source::E2e) {
                return (20, None);
            }
        }
        if 0.3 < set && set < 70. && speed > set + 0.5 {
            return (6, Some((set * 3.6).round_ties_even() as i32));
        }
        (0, None)
    }
}
