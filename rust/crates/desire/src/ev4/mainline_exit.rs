//! Evidence for the EV4 mainline exit exception to the recent-solid timer.
//! This never requests a change or replaces a gap, BSD or current-line check.
use super::{Input, Policy, Road, SideState};

#[derive(Debug)]
pub(super) struct ShortExitDashes {
    opening: u64,
    distance: f64,
    first: f64,
    stamp: f64,
    samples: u8,
}

impl ShortExitDashes {
    fn observe(&mut self, opening: u64, distance: f64, stamp: f64) -> bool {
        if opening != self.opening
            || distance > self.distance + 15.0
            || !(0.0..=0.15).contains(&(stamp - self.stamp))
        {
            return false;
        }
        self.distance = self.distance.min(distance);
        if stamp > self.stamp {
            self.samples = self.samples.saturating_add(1);
            self.stamp = stamp;
        }
        true
    }

    fn ready(&self) -> bool {
        self.samples >= 5 && self.stamp - self.first >= 0.2
    }
}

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
    #[cfg(test)]
    pub(crate) fn observe_exit(
        &mut self,
        i: &Input,
        side: Option<&SideState>,
        direction: u8,
        allow: bool,
    ) {
        self.observe_exit_with_short(i, side, direction, allow, !allow, false);
    }

    pub(crate) fn observe_exit_with_short(
        &mut self,
        i: &Input,
        side: Option<&SideState>,
        direction: u8,
        allow: bool,
        hold_route_lane: bool,
        short_ok: bool,
    ) {
        let previous = self.mainline_exit.take();
        let (Some(road), Some(side)) = (&i.ev4, side) else {
            self.short_exit_dashes = None;
            return;
        };
        let stamp = i.car.lane_line_info_mono_time as f64 * 1e-9;
        let can_now = super::can_now(i);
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
            || !(0.0..=0.15).contains(&(can_now - stamp))
            || i.car.steering_pressed
                && (if left {
                    i.car.steering_torque <= 0.
                } else {
                    i.car.steering_torque >= 0.
                })
        {
            self.short_exit_dashes = None;
            return;
        }
        let s = usize::from(direction - 1);
        let exit_clear_base = (self.dashed_observed[s] || self.dashed_frames[s] > 0)
            && matches!(side.lane_line_info_raw, 10 | 15)
            && self.previous_crossed(road, direction)
            && i.indicator.now >= self.veto_until[s]
            && i.indicator.now >= self.retry_after
            && !road.oem_blind[s];

        let opening_ns = road.guidance.opening_mono_time;
        let line_ns = i.car.lane_line_info_mono_time;
        let stock_now_ns = (can_now * 1e9) as u64;
        let short_clear = short_ok
            && exit_clear_base
            && opening_ns > 0
            && opening_ns <= line_ns
            && line_ns <= stock_now_ns
            && direction == 2
            && i.navigation.atc_type == "fork right"
            && road.guidance.stock_fork_matches(road, i)
            && road.curve_route_state == 1
            && road.guidance.distance <= 150.0
            && !(road.is_exit && road.junction_side == 1)
            && road.lane == road.guidance.mapped
            && road.count == road.guidance.fork_lane;
        if !short_clear
            || self
                .short_exit_dashes
                .as_mut()
                .is_some_and(|dashes| !dashes.observe(opening_ns, distance, stamp))
        {
            self.short_exit_dashes = None;
        }
        if short_clear && hold_route_lane && self.short_exit_dashes.is_none() {
            self.short_exit_dashes = Some(ShortExitDashes {
                opening: opening_ns,
                distance,
                first: stamp,
                stamp,
                samples: 1,
            });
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
        let clear = allow && !hold_route_lane && exit_clear_base;
        if exit.observe(road, side, distance, stamp, clear) {
            self.mainline_exit = Some(exit);
        }
    }

    pub(crate) fn short_exit_ready(&self, i: &Input, hold_route_lane: bool) -> bool {
        !hold_route_lane
            && i.ev4.as_ref().is_some_and(|r| !r.guidance.hold)
            && self
                .short_exit_dashes
                .as_ref()
                .is_some_and(ShortExitDashes::ready)
    }

    pub(super) fn exit_ready(&self, i: &Input, s: usize) -> bool {
        let short_ready = s == 1 && self.short_exit_ready(i, false);
        self.mainline_exit.as_ref().is_some_and(|e| {
            usize::from(e.side - 1) == s
                && (self.dashed_ready(e.side) || short_ready)
                && ((e.samples >= 5
                    && e.stamp == i.car.lane_line_info_mono_time as f64 * 1e-9
                    && e.dashed_since.is_some_and(|start| e.stamp - start >= 0.2))
                    || (short_ready && e.armed && e.expanded))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ev4::route::Guidance;

    #[test]
    fn mainline_exit_and_short_exit_use_boottime_under_suspend_skew() {
        // Simulate 1000 s suspend offset: CLOCK_MONOTONIC = 100 s, CLOCK_BOOTTIME = 1100 s.
        let mut p = Policy::default();
        let mut i = Input {
            lateral_active: true,
            ..Input::default()
        };
        i.indicator.valid = true;
        i.indicator.navigation_valid = true;
        i.indicator.assistant_valid = true;
        i.navigation.atc_type = "fork right".into();
        i.navigation.x_turn_info = 4;
        i.navigation.x_dist_to_turn = 100.0;
        let opening_ns = 1_100_250_000_000_u64;
        i.ev4 = Some(Road {
            controlled: true,
            mainline: true,
            stock: true,
            lane: 2,
            count: 2,
            curve_route_state: 1,
            guidance: Guidance {
                hold: true,
                confirmed: true,
                mapped: 2,
                fork_lane: 3,
                turn: 4,
                distance: 100.0,
                stamp: 1_100_000_000_000,
                opening_mono_time: opening_ns,
                ..Default::default()
            },
            ..Default::default()
        });
        let mut side = SideState::new("right");
        side.lane_line_info_raw = 11;
        // Arm MainlineExit on white solid edge for 0.25 s using boot clock timestamps.
        for k in 0..=5 {
            let dt = k as f64 * 0.05;
            i.indicator.now = 100.0 + dt;
            i.indicator.boot = 1100.0 + dt;
            i.car.lane_line_info_mono_time = ((1100.0 + dt - 0.02) * 1e9) as u64;
            i.ev4.as_mut().unwrap().guidance.stamp = ((1100.0 + dt - 0.05) * 1e9) as u64;
            p.observe_exit_with_short(&i, Some(&side), 2, true, true, true);
        }
        assert!(p.mainline_exit.as_ref().is_some_and(|e| e.armed));

        // Exit lane opens: count expands 2 -> 3, right line turns inner-dashed (15) while hold is still true.
        side.lane_line_info_raw = 15;
        p.dashed_observed[1] = true;
        i.ev4.as_mut().unwrap().count = 3;
        for k in 6..=11 {
            let dt = k as f64 * 0.05;
            i.indicator.now = 100.0 + dt;
            i.indicator.boot = 1100.0 + dt;
            i.car.lane_line_info_mono_time = ((1100.0 + dt - 0.02) * 1e9) as u64;
            i.ev4.as_mut().unwrap().guidance.stamp = ((1100.0 + dt - 0.05) * 1e9) as u64;
            p.observe_exit_with_short(&i, Some(&side), 2, true, true, true);
        }
        assert!(!p.short_exit_ready(&i, true));
        assert!(!p.exit_ready(&i, 1));

        // Release hold: ShortExitDashes immediately satisfies both short_exit_ready and exit_ready.
        i.ev4.as_mut().unwrap().guidance.hold = false;
        assert!(p.short_exit_ready(&i, false));
        assert!(p.exit_ready(&i, 1));
    }
}
