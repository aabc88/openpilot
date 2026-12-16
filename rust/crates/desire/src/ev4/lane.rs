use super::Road;
use crate::{side::SideState, types::Input};

#[derive(Default)]
pub(crate) struct Position {
    edges: [Option<f64>; 2],
    pub lane: u8,
    pub count: u8,
    pub sensor: bool,
    pub confidence: u8, // percent
}

impl Position {
    pub fn update(&mut self, input: &Input, road: &Road, sides: [&SideState; 2]) {
        self.update_for(input, road, sides, true);
    }

    pub fn update_for(&mut self, input: &Input, road: &Road, sides: [&SideState; 2], ev4: bool) {
        self.estimate(
            input,
            sides,
            crate::types::LaneObservation {
                lane: if input.car.can_valid && road.known() {
                    road.lane
                } else {
                    0
                },
                count: road.count,
                mapped: road.guidance.mapped,
                ev4_controlled: ev4 && road.controlled,
                radar_extent: road.radar_lane_extent,
            },
        );
    }

    pub(crate) fn estimate(
        &mut self,
        input: &Input,
        sides: [&SideState; 2],
        obs: crate::types::LaneObservation,
    ) {
        let model = &input.model;
        let width = (model.lane_lines[2][0] - model.lane_lines[1][0]).abs();
        let width = if model.lane_line_probs[1] >= 0.4
            && model.lane_line_probs[2] >= 0.4
            && (2.7..=4.5).contains(&width)
        {
            width
        } else {
            3.45
        };
        self.sensor = !(obs.lane > 0 && obs.lane <= obs.count && obs.count < 15);
        if !self.sensor {
            // Camera and map disagree. Only retain a lane that fits both.
            if obs.mapped != 0 && obs.mapped != obs.count {
                self.lane = if obs.lane <= obs.mapped { obs.lane } else { 0 };
                self.count = 0;
                self.confidence = 0;
                self.edges = [
                    (self.lane != 0).then(|| (f64::from(self.lane) - 0.5) * width),
                    None,
                ];
                return;
            }
            self.lane = obs.lane;
            self.count = obs.count;
            self.confidence = 100;
            self.edges =
                [self.lane - 1, self.count - self.lane].map(|n| Some((f64::from(n) + 0.5) * width));
            return;
        }
        let left = sides[0].lane_line_info_raw;
        let yellow = left / 10 == 2 && !(obs.ev4_controlled && matches!(left, 20 | 25));
        let blue = left / 10 == 3;
        let mut counts = [0u8; 2];
        let mut valid = [false; 2];
        let available = sides.map(|s| s.lane_available || s.edge_available);
        for s in 0..2 {
            let edge = model.road_edges[s][0].abs();
            valid[s] = (1.0..=22.).contains(&edge);
            let mut raw = if valid[s] {
                edge
            } else if available[s] {
                1.5 * width
            } else {
                0.5 * width
            };
            if s == 0 && yellow {
                raw = 0.5 * width;
            } else if s == 0 && blue {
                raw = raw.min(1.5 * width);
            } else if s == 1 && !available[s] && !matches!(sides[s].lane_line_info_mod, 0 | 5) {
                raw = raw.min(0.6 * width);
            }
            let alpha = if !available[s] || s == 0 && yellow {
                0.45
            } else {
                0.18
            };
            let ema = self.edges[s].map_or(raw, |v| alpha * raw + (1. - alpha) * v);
            self.edges[s] = Some(ema);
            if available[s] && !(s == 0 && yellow) {
                let radar = (obs.radar_extent[s] / width)
                    .round_ties_even()
                    .clamp(0., 3.) as u8;
                counts[s] = (((ema - 0.5 * width) / width).round_ties_even() as u8).max(
                    if obs.radar_extent[s] > 0. {
                        radar.max(1)
                    } else {
                        0
                    },
                );
            }
        }
        self.count = (1 + counts[0] + counts[1]).min(6);
        self.lane = (counts[0] + 1).min(self.count);
        self.confidence = 35
            + if valid == [true, true] { 30 } else { 0 }
            + if yellow || blue || available.contains(&false) {
                15
            } else {
                0
            };
    }
    pub fn completed(&mut self, direction: u8) {
        if direction != 1 && direction != 2 {
            return;
        }
        for (s, edge) in self.edges.iter_mut().enumerate() {
            if let Some(v) = edge {
                *v = if usize::from(direction) == s + 1 {
                    (*v - 3.45).max(3.45 * 0.5)
                } else {
                    *v + 3.45
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mismatched_mapped_lane_count_clears_count_and_confidence() {
        let input = Input::default();
        let sides = [SideState::new("left"), SideState::new("right")];
        let mut pos = Position::default();
        let mut road = Road {
            lane: 2,
            count: 3,
            ..Road::default()
        };
        road.guidance.mapped = 2;
        pos.update(&input, &road, [&sides[0], &sides[1]]);
        assert!(!pos.sensor);
        assert_eq!(pos.lane, 2);
        assert_eq!(pos.count, 0);
        assert_eq!(pos.confidence, 0);

        road.lane = 3;
        pos.update(&input, &road, [&sides[0], &sides[1]]);
        assert!(!pos.sensor);
        assert_eq!(pos.lane, 0);
        assert_eq!(pos.count, 0);
        assert_eq!(pos.confidence, 0);

        road.lane = 2;
        road.guidance.mapped = 3;
        pos.update(&input, &road, [&sides[0], &sides[1]]);
        assert!(!pos.sensor);
        assert_eq!(pos.lane, 2);
        assert_eq!(pos.count, 3);
        assert_eq!(pos.confidence, 100);
    }
}
