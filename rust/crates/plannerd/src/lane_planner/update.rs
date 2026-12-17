use super::LanePlanner;
use crate::{parameters::Parameters, Error};
use openpilot_control_policy::math::{clip, interp, maximum, minimum};

pub const KEEP_MIN_DISTANCE_FROM_LANE: f64 = 1.35;
pub const KEEP_MIN_DISTANCE_FROM_EDGELANE: f64 = 1.15;
pub const ROAD_EDGE_STD_MAX: f64 = 0.5;
pub const CLAMP_PROB_ON: f64 = 0.5;
pub const CLAMP_PROB_OFF: f64 = 0.3;

fn read_clamp_settings(parameters: &mut impl Parameters) -> Result<(bool, f64, f64), Error> {
    let enabled = parameters.boolean_or_default("ClampEnable", true)?;
    let min_lane = match parameters.optional_float("ClampMinDistLane")? {
        Some(cm) if cm.is_finite() => clip(cm * 0.01, 0.0, 3.0),
        _ => KEEP_MIN_DISTANCE_FROM_LANE,
    };
    let min_edge = match parameters.optional_float("ClampMinDistEdge")? {
        Some(cm) if cm.is_finite() => clip(cm * 0.01, 0.0, 3.0),
        _ => KEEP_MIN_DISTANCE_FROM_EDGELANE,
    };
    Ok((enabled, min_lane, min_edge))
}

impl LanePlanner {
    pub fn update_lane_geometry(&mut self, speed: f64) -> Result<(), Error> {
        let mut l_prob = self.probabilities[0];
        let mut r_prob = self.probabilities[1];
        let width: [f64; 33] = std::array::from_fn(|i| self.right_y[i] - self.left_y[i]);
        let mut modifiers = [0.; 3];
        for (index, time) in [0., 1.5, 3.].into_iter().enumerate() {
            let width_at_time = interp(time * (speed + 7.), &self.x, &width)?;
            modifiers[index] = interp(width_at_time, &[4.5, 6.], &[1., 0.])?;
        }
        let modifier = minimum(minimum(modifiers[0], modifiers[1]), modifiers[2]);
        l_prob *= modifier;
        r_prob *= modifier;

        let l_std_mod = interp(self.deviations[0], &[0.15, 0.3], &[1., 0.])?;
        let r_std_mod = interp(self.deviations[1], &[0.15, 0.3], &[1., 0.])?;
        l_prob *= l_std_mod;
        r_prob *= r_std_mod;

        self.l_prob = l_prob;
        self.r_prob = r_prob;

        let current_width = width[0].abs();
        if l_prob > 0.5 && r_prob > 0.5 && self.lane_change_multiplier > 0.5 {
            self.width_last = self.width_filter.update(current_width);
        } else {
            self.width_filter.update(self.width_last);
        }
        self.lane_width = self.width_filter.value();
        Ok(())
    }

    pub fn apply_min_distance_clamp(
        &mut self,
        path: &mut [[f64; 3]; 33],
        speed: f64,
        parameters: &mut impl Parameters,
    ) -> Result<(), Error> {
        self.clamp_max_correction = 0.0;
        self.clamp_sides.clear();
        let (enabled, min_dist_lane, min_dist_edge) = read_clamp_settings(parameters)?;
        if !enabled {
            self.clamp_left_active = false;
            self.clamp_right_active = false;
            return Ok(());
        }
        if self.lane_change_multiplier < 0.5 {
            self.clamp_left_active = false;
            self.clamp_right_active = false;
            return Ok(());
        }
        let strength = interp(speed * 3.6, &[5.0, 10.0], &[0.0, 1.0])?;
        if strength <= 0.0 {
            return Ok(());
        }

        if self.l_prob > CLAMP_PROB_ON {
            self.clamp_left_active = true;
        } else if self.l_prob < CLAMP_PROB_OFF {
            self.clamp_left_active = false;
        }
        if self.r_prob > CLAMP_PROB_ON {
            self.clamp_right_active = true;
        } else if self.r_prob < CLAMP_PROB_OFF {
            self.clamp_right_active = false;
        }

        let mut lo = [f64::NEG_INFINITY; 33];
        let mut hi = [f64::INFINITY; 33];
        if self.clamp_left_active {
            for (i, point) in path.iter().enumerate() {
                let bound = interp(point[0], &self.x, &self.left_y)? + min_dist_lane;
                if bound.is_finite() {
                    lo[i] = maximum(lo[i], bound);
                }
            }
        } else if self.edges_valid && self.le_std < ROAD_EDGE_STD_MAX {
            for (i, point) in path.iter().enumerate() {
                let bound = interp(point[0], &self.edge_x, &self.le_y)? + min_dist_edge;
                if bound.is_finite() {
                    lo[i] = maximum(lo[i], bound);
                }
            }
        }
        if self.clamp_right_active {
            for (i, point) in path.iter().enumerate() {
                let bound = interp(point[0], &self.x, &self.right_y)? - min_dist_lane;
                if bound.is_finite() {
                    hi[i] = minimum(hi[i], bound);
                }
            }
        } else if self.edges_valid && self.re_std < ROAD_EDGE_STD_MAX {
            for (i, point) in path.iter().enumerate() {
                let bound = interp(point[0], &self.edge_x, &self.re_y)? - min_dist_edge;
                if bound.is_finite() {
                    hi[i] = minimum(hi[i], bound);
                }
            }
        }

        if !lo.iter().any(|v| v.is_finite()) && !hi.iter().any(|v| v.is_finite()) {
            return Ok(());
        }

        let mut max_abs_correction = 0.0_f64;
        let mut has_left = false;
        let mut has_right = false;
        for (i, point) in path.iter_mut().enumerate() {
            let target = if lo[i] > hi[i] {
                (lo[i] + hi[i]) * 0.5
            } else {
                clip(point[1], lo[i], hi[i])
            };
            let correction = target - point[1];
            max_abs_correction = maximum(max_abs_correction, correction.abs());
            if correction > 0.005 {
                has_left = true;
            }
            if correction < -0.005 {
                has_right = true;
            }
            point[1] += strength * correction;
        }
        self.clamp_max_correction = max_abs_correction * strength;
        if has_left {
            self.clamp_sides.push('L');
        }
        if has_right {
            self.clamp_sides.push('R');
        }
        Ok(())
    }
}
