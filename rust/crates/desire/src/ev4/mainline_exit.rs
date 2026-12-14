//! Evidence for the EV4 mainline exit exception to the recent-solid timer.
//! This never requests a change or replaces a gap, BSD or current-line check.
use super::{Input, Policy, Road, SideState};

#[derive(Debug)]
pub(super) struct MainlineExit {
    side: u8,
    lanes: u8,
    distance: f64,
    first: f64,
    stamp: f64,
    armed: bool,
    expanded: bool,
    dashed_since: Option<f64>,
    samples: u8,
}

impl MainlineExit {
    fn observe(
        &mut self,
        road: &Road,
        side: &SideState,
        distance: f64,
        stamp: f64,
        clear: bool,
    ) -> bool {
        let left = self.side == 1;
        let at_edge = road.count == self.lanes && road.lane == if left { 1 } else { self.lanes };
        let expanded =
            road.count == self.lanes + 1 && road.lane == if left { 2 } else { self.lanes };
        let junction = road.is_exit && road.junction_distance > 0.;
        if (junction
            && road.junction_side == 3 - self.side
            && road.junction_distance <= distance + 15.)
            || stamp - self.first > 25.
            || !(0.0..=0.15).contains(&(stamp - self.stamp))
            || distance > self.distance + 15.
            || !(at_edge || expanded)
            || self.expanded && !expanded
            || !self.armed && (!at_edge || side.lane_line_info_raw != 11)
        {
            return false;
        }
        self.distance = self.distance.min(distance);
        let fresh = stamp > self.stamp;
        self.stamp = stamp;
        self.expanded = expanded;
        self.armed |= stamp - self.first >= 0.2;
        let confirmed = junction
            && road.junction_side == self.side
            && (road.junction_distance - distance).abs() <= 15.
            && side.lane_available
            && side.edge_available;
        if !(self.armed && clear && (expanded || confirmed)) {
            self.dashed_since = None;
            self.samples = 0;
        } else if fresh {
            self.dashed_since.get_or_insert(stamp);
            self.samples = self.samples.saturating_add(1);
        }
        true
    }
}

impl Policy {
    pub(crate) fn observe_exit(
        &mut self,
        i: &Input,
        side: Option<&SideState>,
        direction: u8,
        allow: bool,
    ) {
        let previous = self.mainline_exit.take();
        let (Some(road), Some(side)) = (&i.ev4, side) else {
            return;
        };
        let stamp = i.car.lane_line_info_mono_time as f64 * 1e-9;
        let distance = i.navigation.x_dist_to_turn;
        let left = direction == 1;
        if !matches!(direction, 1 | 2)
            || !road.controlled
            || !road.mainline
            || !road.stock
            || !road.known()
            || road.count < 2
            || !i.lateral_active
            || !i.car.can_valid
            || !i.indicator.valid
            || !i.indicator.navigation_valid
            || !i.indicator.assistant_valid
            || i.car.trailer_connected
            || !(distance > 0. && distance <= 500.)
            || i.navigation.atc_type != if left { "fork left" } else { "fork right" }
            || i.navigation.x_turn_info != if left { 3 } else { 4 }
            || road.earlier_exit(distance, direction)
            || stamp <= 0.
            || !(0.0..=0.15).contains(&(i.indicator.now - stamp))
            || i.car.steering_pressed
                && (if left {
                    i.car.steering_torque <= 0.
                } else {
                    i.car.steering_torque >= 0.
                })
        {
            return;
        }
        let mut exit = if let Some(old) = previous.filter(|e| e.side == direction) {
            old
        } else {
            if road.lane != if left { 1 } else { road.count } || side.lane_line_info_raw != 11 {
                return;
            }
            MainlineExit {
                side: direction,
                lanes: road.count,
                distance,
                first: stamp,
                stamp,
                armed: false,
                expanded: false,
                dashed_since: None,
                samples: 0,
            }
        };
        let s = usize::from(direction - 1);
        let clear = allow
            && self.dashed_frames[s] > 0
            && matches!(side.lane_line_info_raw, 10 | 15)
            && self.previous_crossed(road, direction)
            && i.indicator.now >= self.veto_until[s]
            && i.indicator.now >= self.retry_after
            && !road.oem_blind[s];
        if exit.observe(road, side, distance, stamp, clear) {
            self.mainline_exit = Some(exit);
        }
    }

    pub(super) fn exit_ready(&self, i: &Input, s: usize) -> bool {
        self.mainline_exit.as_ref().is_some_and(|e| {
            usize::from(e.side - 1) == s
                && self.dashed_ready(e.side)
                && e.samples >= 5
                && e.stamp == i.car.lane_line_info_mono_time as f64 * 1e-9
                && e.dashed_since.is_some_and(|start| e.stamp - start >= 0.2)
        })
    }
}
