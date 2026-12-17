use super::LateralPlanner;
use crate::lane_planner::LanePlanner;
use openpilot_control_policy::math::maximum;

#[derive(Debug, serde::Serialize)]
pub struct Output {
    pub path_points: Vec<f64>,
    pub headings: [f64; 17],
    pub distances: [f64; 17],
    pub curvatures: [f64; 17],
    pub curvature_rates: [f64; 17],
    pub solution_valid: bool,
    pub use_lane_lines: bool,
    pub lane_width: f64,
    pub position: [Vec<f64>; 3],
    pub debug_text: String,
}

pub(super) fn format_debug_text(lane: &LanePlanner) -> String {
    if lane.clamp_max_correction > 0.005 {
        format!(
            "{:.1}m | {:.1}m | {:.1}m | clamp={}{:.0}cm",
            lane.side_widths[0],
            lane.lane_width,
            lane.side_widths[1],
            lane.clamp_sides,
            lane.clamp_max_correction * 100.0
        )
    } else {
        format!(
            "{:.1}m | {:.1}m | {:.1}m",
            lane.side_widths[0], lane.lane_width, lane.side_widths[1]
        )
    }
}

impl LateralPlanner {
    pub fn output(&self) -> Output {
        let curvature_divisor = maximum(self.ego_speed, 6.);
        Output {
            path_points: self.y.to_vec(),
            headings: std::array::from_fn(|i| self.mpc.x[i][2]),
            distances: std::array::from_fn(|i| self.mpc.x[i][0]),
            curvatures: std::array::from_fn(|i| {
                self.mpc.x[i][3]
                    / if self.planned_speed[i].is_nan() {
                        f64::NAN
                    } else {
                        maximum(self.planned_speed[i], 6.)
                    }
            }),
            curvature_rates: std::array::from_fn(|i| {
                if i < 16 {
                    self.mpc.u[i][0] / curvature_divisor
                } else {
                    0.
                }
            }),
            solution_valid: self.invalid_count < 2,
            use_lane_lines: self.lanes_active,
            lane_width: self.lane.lane_width,
            position: [
                self.mpc.x.iter().map(|row| row[0]).collect(),
                self.mpc.x.iter().map(|row| row[1]).collect(),
                self.path.iter().map(|row| row[2]).collect(),
            ],
            debug_text: format_debug_text(&self.lane),
        }
    }
}
