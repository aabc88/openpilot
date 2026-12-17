//! GV80 / `0x4B5`–`0x4B8`–`0x4DE` stock-navigation horizon, FRC 4/5 ghost-bump
//! burst filter, and `0x4A3` 40 m / 500 m `TollExist` cooldown.
//!
//! Ported from `opendbc/car/hyundai/carstate.py` (including PR #102 / `bde6472759`).

use super::{profile::Segment, Event, EventType, Input, Navigation};
use crate::brands::hyundai::{wire::Values, Error};
use num_traits::ToPrimitive;

pub const SEGMENT_4B5_ACTIVE_MASK: u8 = 0x08;
pub const SEGMENT_4B5_TIMEOUT_NS: i128 = 600_000_000_000;
pub const POSITION_INVALID_OFFSET: i64 = 8191;
pub const POSITION_INVALID_AVG_SPEED: i64 = 511;
pub const GV80_BUMP_RESET_KEEP_DISTANCE: f64 = 120.0;
pub const GV80_FRC5_BUMP_MAX_SPEED: f64 = 55.0 / 3.6;
pub const GV80_FRC5_BUMP_MAX_SPEED_LIMIT: f64 = 60.0;
pub const GV80_FRC5_BUMP_BURST_HALF_WINDOW: f64 = 150.0;
pub const GV80_FRC5_BUMP_BURST_COUNT: usize = 3;
pub const GV80_BUMP_HISTORY_KEEP: f64 = 600.0;
pub const GV80_TOLL_EXIST_COOLDOWN: f64 = 500.0;
pub const GV80_BUMP_FAR_OFFSET_THRESHOLD: u32 = 700;
pub const GV80_BUMP_FAR_OFFSET_SCALE: f64 = 0.994;
pub const GV80_RESET_TURN_STEER_DEG: f64 = 60.0;
pub const GV80_RESET_STEER_WINDOW_FRAMES: usize = 300;
pub const GV80_BUMP_PAIR_CHAIN_GAP: f64 = 60.0;
pub const GV80_BUMP_PAIR_MAX_KEEP: f64 = 180.0;

fn value_i64(values: &Values, key: &str, default: i64) -> i64 {
    values.get(key).map_or(default, |v| v.trunc() as i64)
}

impl Navigation {
    pub fn is_alt_legacy_navi_arch(&self) -> bool {
        !self.wrapped
            && !self.ev4
            && !self.segment_4b9_seen
            && (self.position_4de_seen || self.segment_4b5_seen)
    }

    pub fn gv80_update_road_horizon(&mut self, start_distance: f64, road_class: u8) {
        if road_class == 0 {
            return;
        }
        let mut cover = None;
        for &entry in &self.gv80_road_horizon {
            if entry.0 <= self.total_distance {
                cover = Some(entry);
            }
        }
        let mut horizon: Vec<(f64, u8)> = self
            .gv80_road_horizon
            .iter()
            .copied()
            .filter(|entry| (entry.0 - start_distance).abs() >= 15.0)
            .collect();
        if let Some(cover_entry) = cover {
            if !horizon.contains(&cover_entry) {
                horizon.push(cover_entry);
            }
        }
        horizon.push((start_distance, road_class));
        horizon.sort_by(|a, b| a.0.total_cmp(&b.0));
        let behind_count = horizon
            .iter()
            .filter(|entry| entry.0 <= self.total_distance)
            .count();
        if behind_count > 1 {
            horizon.drain(..behind_count - 1);
        }
        if horizon.len() > 32 {
            horizon.truncate(32);
        }
        self.gv80_road_horizon = horizon;
    }

    pub fn gv80_current_road_class(&self) -> Option<u8> {
        let mut current = None;
        for &(start_distance, road_class) in &self.gv80_road_horizon {
            if start_distance > self.total_distance {
                break;
            }
            current = Some(road_class);
        }
        current
    }

    pub fn gv80_bump_output_allowed(&self) -> bool {
        self.school_active || self.gv80_current_road_class() == Some(6)
    }

    pub fn gv80_bump_burst(&self, target: f64) -> bool {
        let nearby = self
            .gv80_bump_history
            .iter()
            .filter(|&&past| (past - target).abs() <= GV80_FRC5_BUMP_BURST_HALF_WINDOW)
            .count();
        nearby >= GV80_FRC5_BUMP_BURST_COUNT
    }

    pub fn gv80_record_bump_target(&mut self, target: f64) {
        let min_keep = self.total_distance - GV80_BUMP_HISTORY_KEEP;
        self.gv80_bump_history.retain(|&past| past >= min_keep);
        self.gv80_bump_history.push(target);
        if self.gv80_bump_history.len() > 32 {
            let excess = self.gv80_bump_history.len() - 32;
            self.gv80_bump_history.drain(..excess);
        }
    }

    pub fn gv80_bump_event_allowed(
        &self,
        event: &Event,
        v_ego: f64,
        on_controlled_access: bool,
        speed_limit: f64,
    ) -> bool {
        if self.gv80_bump_output_allowed() {
            return true;
        }
        if on_controlled_access || !matches!(self.gv80_current_road_class(), Some(4 | 5)) {
            return false;
        }
        if !(0.0 < speed_limit && speed_limit < GV80_FRC5_BUMP_MAX_SPEED_LIMIT) {
            return false;
        }
        if v_ego > GV80_FRC5_BUMP_MAX_SPEED {
            return false;
        }
        !self.gv80_bump_burst(event.target)
    }

    pub fn gv80_prune_bumps_on_reset(&mut self, road_class_4b4: u8) {
        let max_abs_steer = self
            .gv80_steer_history
            .iter()
            .copied()
            .fold(0.0_f64, f64::max);
        let major_road_entry = (1..=4).contains(&road_class_4b4);
        if max_abs_steer < GV80_RESET_TURN_STEER_DEG && !major_road_entry {
            return;
        }
        let mut keep_ids = Vec::new();
        let mut last_kept_target: Option<f64> = None;
        for event in &self.events {
            if event.kind != EventType::Bump {
                continue;
            }
            let dist = event.target - self.total_distance;
            if dist <= GV80_BUMP_RESET_KEEP_DISTANCE {
                keep_ids.push(event.id);
                last_kept_target = Some(event.target);
            } else if last_kept_target.is_some_and(|prev| {
                event.target - prev <= GV80_BUMP_PAIR_CHAIN_GAP
                    && dist <= GV80_BUMP_PAIR_MAX_KEEP
            }) {
                keep_ids.push(event.id);
                last_kept_target = Some(event.target);
            }
        }
        self.events
            .retain(|event| event.kind != EventType::Bump || keep_ids.contains(&event.id));
    }

    /// Update GV80 `0x4A3` `TollExist` fixed 40 m target + 500 m cooldown (`carstate.py:1884-1921`).
    /// Returns the remaining distance (0..=1000 m) to emit as `vehicleNaviTurnInfo = 6` if valid.
    pub fn gv80_update_tollgate(&mut self, hda: Option<&Values>, hda_fresh: bool) -> Option<f64> {
        if !self.gv80_navi {
            return None;
        }
        if hda_fresh && hda.is_some_and(|v| value_i64(v, "TollExist", 0) > 0) {
            if self
                .gv80_toll_cooldown_until
                .is_none_or(|until| self.total_distance >= until)
            {
                let near_tg = self.total_distance + 40.0;
                self.gv80_tollgate_target = Some(
                    self.gv80_tollgate_target
                        .map_or(near_tg, |target| target.min(near_tg)),
                );
            }
        }
        if self
            .gv80_tollgate_target
            .is_some_and(|target| target < self.total_distance - 15.0)
        {
            self.gv80_tollgate_target = None;
            self.gv80_toll_cooldown_until = Some(self.total_distance + GV80_TOLL_EXIST_COOLDOWN);
        }
        self.gv80_tollgate_target
            .map(|target| target - self.total_distance)
            .filter(|&dist| (0.0..=1000.0).contains(&dist))
    }

    /// Consume `0x4DE` position, `0x4B5` segment, and `0x4B4` road-class horizon for
    /// non-EV4/PV5 CAN-FD head units (`carstate.py:3368-3506`).
    /// Returns `(position_4de_recent_valid, range_section_active_4de)`.
    pub(super) fn gv80_update_4de_4b5_4b4(
        &mut self,
        input: &Input<'_>,
    ) -> Result<(bool, bool), Error> {
        if self.wrapped || self.ev4 {
            return Ok((false, false));
        }

        let mut position_4de_recent_valid = false;
        let mut range_section_active_4de = false;
        if input.position_4de_size == 8 {
            if let Some(pos_4de) = input.position_4de {
                let ts_4de = input.position_4de_timestamp;
                if ts_4de > 0 {
                    let off_4de = value_i64(pos_4de, "POS_OFFSET", POSITION_INVALID_OFFSET);
                    let path_4de = value_i64(pos_4de, "POS_PATH_INDEX", 0);
                    let avg_4de =
                        value_i64(pos_4de, "POS_RANGE_AVG_SPEED", POSITION_INVALID_AVG_SPEED);
                    let frame_valid = off_4de != POSITION_INVALID_OFFSET
                        && !matches!(path_4de, 0 | 63)
                        && avg_4de != POSITION_INVALID_AVG_SPEED;
                    let frame_sentinel = off_4de == POSITION_INVALID_OFFSET
                        && path_4de == 0
                        && avg_4de == POSITION_INVALID_AVG_SPEED;
                    if (frame_valid || frame_sentinel) && !self.segment_4b9_seen {
                        self.position_4de_seen = true;
                    }
                    let age_4de = i128::from(input.last_update) - i128::from(ts_4de);
                    if frame_valid && (0..=1_000_000_000).contains(&age_4de) {
                        position_4de_recent_valid = true;
                        range_section_active_4de = 0 < avg_4de && avg_4de < POSITION_INVALID_AVG_SPEED;
                    }
                }
            }
        }

        if !self.segment_4b9_seen && (input.segment_4b5_size == 8 || self.segment_4b5_seen) {
            let ts_4b5 = if input.segment_4b5_size == 8 {
                input.segment_4b5_timestamp
            } else {
                0
            };
            if let Some(seg_values) = input
                .segment_4b5
                .filter(|_| ts_4b5 > self.segment_4b5_timestamp)
            {
                self.segment_4b5_timestamp = ts_4b5;
                let seg = Segment::decode(seg_values)?;
                let byte5 = seg_values
                    .get("BYTE_5")
                    .copied()
                    .unwrap_or(0.)
                    .to_u8()
                    .unwrap_or(0);
                let road_class_4b5 = byte5 & 0x07;
                if !matches!(seg.path, 0 | 63)
                    && i64::from(seg.offset) != POSITION_INVALID_OFFSET
                    && road_class_4b5 != 7
                {
                    self.segment_4b5_seen = true;
                }
                if self.segment_4b5_seen
                    && !matches!(seg.path, 0 | 63)
                    && i64::from(seg.offset) != POSITION_INVALID_OFFSET
                    && road_class_4b5 != 7
                {
                    self.gv80_update_road_horizon(
                        self.total_distance + f64::from(seg.offset),
                        road_class_4b5,
                    );
                    let guidance_active = (byte5 & SEGMENT_4B5_ACTIVE_MASK) != 0;
                    self.curve.apply_segment(
                        &Segment {
                            offset: seg.offset,
                            route: u8::from(guidance_active),
                            path: seg.path,
                            road: road_class_4b5,
                        },
                        ts_4b5,
                    );
                    if guidance_active {
                        self.segment_timestamp = ts_4b5;
                        let prev = (self.route_state, self.route_path);
                        self.route_state = 1;
                        self.route_path = Some(seg.path);
                        self.segment_4b5_active = true;
                        if self.mode >= 2 && prev.0 == 1 && prev.1 != self.route_path {
                            self.clear_route_filtered();
                        }
                    } else {
                        if self.segment_4b5_active {
                            self.route_reset_timestamp = ts_4b5;
                            self.route_state = 2;
                            self.route_path = None;
                            self.clear_events();
                            self.curve.clear();
                            self.clear_speed_zone();
                            self.clear_school();
                        }
                        self.segment_4b5_active = false;
                    }
                }
            } else if self.segment_4b5_active
                && i128::from(input.last_update) - i128::from(self.segment_timestamp)
                    > SEGMENT_4B5_TIMEOUT_NS
            {
                self.route_reset_timestamp = input.last_update;
                self.route_state = 2;
                self.route_path = None;
                self.segment_4b5_active = false;
                self.clear_events();
                self.curve.clear();
                self.clear_speed_zone();
                self.clear_school();
            }
        }

        if self.is_alt_legacy_navi_arch() {
            if let Some(pos_raw) = input.position_4b4_raw {
                if input.position_timestamp > self.gv80_horizon_timestamp {
                    self.gv80_horizon_timestamp = input.position_timestamp;
                    let raw = u64::from_le_bytes(pos_raw);
                    let path_index = ((raw >> 13) & 0x3f) as u8;
                    let road_class = pos_raw[3] & 0x07;
                    if path_index == 0 {
                        self.gv80_road_horizon = if road_class > 0 {
                            vec![(self.total_distance, road_class)]
                        } else {
                            Vec::new()
                        };
                        if self.gv80_navi {
                            self.gv80_tollgate_target = None;
                        }
                        self.gv80_prune_bumps_on_reset(road_class);
                        self.route_reset_timestamp = input.position_timestamp;
                        self.curve.clear();
                    } else if path_index == 8 {
                        self.gv80_update_road_horizon(
                            self.total_distance + (raw & 0x1fff) as f64,
                            road_class,
                        );
                        if !matches!(self.curve.route_state, 0 | 1) {
                            self.curve.apply_segment(
                                &Segment {
                                    offset: (raw & 0x1fff) as u16,
                                    route: 0,
                                    path: 8,
                                    road: road_class,
                                },
                                input.position_timestamp,
                            );
                        }
                    }
                }
            }
        }

        Ok((position_4de_recent_valid, range_section_active_4de))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::{
        navigation::{Input, Navigation, Output},
        wire::values,
    };

    fn make_alt_nav(road_class: u8) -> Navigation {
        let mut nav = Navigation::with(false, false, 3., 1, false);
        nav.gv80_navi = true;
        nav.position_4de_seen = true;
        nav.gv80_road_horizon = vec![(0.0, road_class)];
        nav
    }

    fn bump_distance(nav: &mut Navigation, v_ego: f64, speed_limit: f64) -> f64 {
        let mut output = Output {
            speed_limit,
            ..Output::default()
        };
        let input = Input {
            last_update: 1_000_000_000,
            v_ego,
            ..Input::default()
        };
        nav.update_events(&input, &mut output, false).unwrap();
        output.bump_distance
    }

    #[test]
    fn gv80_frc45_bump_allows_low_speed_non_arterial_and_blocks_sl0_fast_sl60_frc3() {
        let mut nav = make_alt_nav(5);
        nav.add_event(EventType::Bump, 0.0, 6, 450);

        // FRC 5 with known limit 30 kph and v_ego 30 kph -> allowed.
        assert!((bump_distance(&mut nav, 30.0 / 3.6, 30.0) - 450.0).abs() < 1e-6);
        // Unknown speed limit (0) on FRC 5 -> blocked.
        assert_eq!(bump_distance(&mut nav, 30.0 / 3.6, 0.0), 0.0);
        // High speed (70 > 55 kph) on FRC 5 -> blocked.
        assert_eq!(bump_distance(&mut nav, 70.0 / 3.6, 30.0), 0.0);
        // Arterial speed limit (>= 60 kph) on FRC 5 -> blocked.
        assert_eq!(bump_distance(&mut nav, 30.0 / 3.6, 60.0), 0.0);

        // FRC 4 at 30 kph with 50 kph limit -> allowed.
        nav.gv80_road_horizon = vec![(0.0, 4)];
        assert!((bump_distance(&mut nav, 30.0 / 3.6, 50.0) - 450.0).abs() < 1e-6);

        // FRC 3 -> always blocked even at low speed and 30 kph limit.
        nav.gv80_road_horizon = vec![(0.0, 3)];
        assert_eq!(bump_distance(&mut nav, 30.0 / 3.6, 30.0), 0.0);
    }

    #[test]
    fn gv80_frc5_bump_burst_is_blocked_but_pair_is_kept_and_frc6_allows_burst() {
        let mut pair = make_alt_nav(5);
        for off in [60, 110] {
            pair.add_event(EventType::Bump, 0.0, 6, off);
        }
        assert!((bump_distance(&mut pair, 20.0 / 3.6, 50.0) - 60.0).abs() < 1e-6);

        let mut burst = make_alt_nav(5);
        for off in [60, 115, 170, 230, 290] {
            burst.add_event(EventType::Bump, 0.0, 6, off);
        }
        assert_eq!(bump_distance(&mut burst, 20.0 / 3.6, 50.0), 0.0);

        // Same dense burst on FRC 6 (residential / local street) is allowed.
        burst.gv80_road_horizon = vec![(0.0, 6)];
        assert!((bump_distance(&mut burst, 20.0 / 3.6, 50.0) - 60.0).abs() < 1e-6);
    }

    #[test]
    fn gv80_toll_exist_arms_40m_and_500m_cooldown_does_not_rearm_or_block_4b8() {
        let mut nav = make_alt_nav(1);
        let hda = values(&[("TollExist", 1.0)]);
        assert_eq!(nav.gv80_update_tollgate(Some(&hda), true), Some(40.0));

        // Passing > 15 m beyond target clears it and starts a 500 m cooldown (to 556.0 m).
        for dist in [56.0, 200.0, 400.0, 555.0] {
            nav.total_distance = dist;
            assert_eq!(nav.gv80_update_tollgate(Some(&hda), true), None, "dist={dist}");
        }

        // After cooldown expires, TollExist arms 40 m again.
        nav.total_distance = 557.0;
        assert_eq!(nav.gv80_update_tollgate(Some(&hda), true), Some(40.0));

        // Cooldown must NOT block a real 0x4B8 kind=8 tollgate preview target.
        let mut nav2 = make_alt_nav(1);
        nav2.gv80_toll_cooldown_until = Some(1000.0);
        nav2.gv80_tollgate_target = Some(300.0);
        assert_eq!(nav2.gv80_update_tollgate(None, true), Some(300.0));
    }
}
