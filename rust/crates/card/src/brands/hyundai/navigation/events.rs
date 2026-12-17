use super::{EventType, Input, Navigation, Output, Profile};
use crate::brands::hyundai::Error;

impl Navigation {
    pub fn update_events(
        &mut self,
        input: &Input<'_>,
        output: &mut Output,
        camera: bool,
    ) -> Result<bool, Error> {
        output.bump_distance = 0.;
        output.school_zone = false;
        output.active = false;
        output.section_active = false;
        output.speed = 0.;
        if !self.ev4 && !self.wrapped {
            if self.gv80_steer_history.len() == super::gv80::GV80_RESET_STEER_WINDOW_FRAMES {
                self.gv80_steer_history.pop_front();
            }
            self.gv80_steer_history
                .push_back(input.steering_angle_deg.abs());
        }
        if self.wrapped {
            self.pv5_section(input)?;
        }
        let hda = self.ev4 && input.hda_timestamp > 0;
        self.available = self.available
            || input.profile_timestamp > 0
            || input.profile_4b8_timestamp > 0
            || hda
            || self.speed_zone_active;
        output.available = self.available;
        self.camera_target = None;
        let camera_speed = if camera { output.speed_limit } else { 0. };
        if camera_speed != self.camera_speed {
            self.camera_status_target = if camera_speed > 0. {
                Some(self.total_distance + camera_speed * self.distance_time)
            } else {
                None
            };
            self.camera_speed = camera_speed;
        }
        let position_seen = input.position_timestamp > 0;
        let position_age = i128::from(input.last_update) - i128::from(input.position_timestamp);
        let recent = position_seen && (0..=1_000_000_000).contains(&position_age);
        let range = if recent {
            input
                .position
                .and_then(|data| data.get("POS_RANGE_AVG_SPEED"))
                .copied()
                .unwrap_or(0.)
                .trunc()
        } else {
            0.
        };
        let section = range > 0. && range <= 255.;
        self.curve.total_distance = self.total_distance;
        self.update_route(input)?;
        let (position_4de_recent_valid, range_section_active_4de) =
            self.gv80_update_4de_4b5_4b4(input)?;
        let alt_navi_arch = self.is_alt_legacy_navi_arch();
        let section = if alt_navi_arch { false } else { section };
        let curve_reset = self
            .route_reset_timestamp
            .max(self.curve.route_reset_timestamp);
        if let Some(proshort) = input.proshort {
            self.curve.consume_proshort(
                proshort,
                input.proshort_timestamp,
                curve_reset,
                self.total_distance,
                false,
            );
        }
        if !self.wrapped && !self.ev4 && input.proshort_4b7_size == 8 {
            if let Some(proshort) = input.proshort_4b7 {
                self.curve.consume_proshort(
                    proshort,
                    input.proshort_4b7_timestamp,
                    curve_reset,
                    self.total_distance,
                    true,
                );
            }
        }
        if let Some(ramp) = input.ramp {
            self.curve.consume_ramp(
                ramp,
                input.ramp_timestamp,
                curve_reset,
                self.total_distance,
                false,
            );
        }
        if !self.wrapped && !self.ev4 && input.ramp_4b0_size == 8 {
            if let Some(ramp) = input.ramp_4b0 {
                self.curve.consume_ramp(
                    ramp,
                    input.ramp_4b0_timestamp,
                    curve_reset,
                    self.total_distance,
                    true,
                );
            }
        }
        if self.ev4 {
            // EV4 evaluates ramp/curve outputs in state_navigation after ev4_guidance
            // populates 0x2A3 TBT and after consuming the full 0x09A stub burst.
            output.curve.route_active = self.curve.route_active;
            output.curve.route_state = self.curve.route_state;
        } else {
            if let Some(stub) = input.stub {
                self.curve.consume_stub(
                    stub,
                    input.stub_timestamp,
                    curve_reset,
                    self.total_distance,
                );
            }
            output.curve = self.curve.update_outputs(
                self.total_distance,
                input.hda,
                input.hda_timestamp,
                input.last_update,
                input.blinkers,
            );
        }
        let controlled_access = self.controlled_access(input);
        if controlled_access {
            self.clear_school();
        }
        if self.mode == 0 && !self.school_control {
            return Ok(false);
        }
        if let Some(data) = input.profile {
            let timestamp = input.profile_timestamp;
            if timestamp > self.profile_timestamp {
                self.profile_timestamp = timestamp;
                self.handle_profile(data, timestamp, output, camera, controlled_access, false)?;
                if self.wrapped || self.ev4 {
                    if let Some(slot1) = input.profile_slot1_raw.and_then(Profile::decode_slot1) {
                        self.handle_decoded_profile(
                            slot1,
                            timestamp,
                            output,
                            camera,
                            controlled_access,
                            false,
                        );
                    }
                }
            }
        }
        // carrot a76e989f: GV80 head units send the same PROLONG profile on 0x4B8.
        if let Some(data) = input.profile_4b8 {
            let timestamp = input.profile_4b8_timestamp;
            if !self.wrapped && !self.ev4 && timestamp > self.profile_4b8_timestamp {
                self.profile_4b8_timestamp = timestamp;
                self.handle_profile(data, timestamp, output, camera, controlled_access, true)?;
            }
        }
        if alt_navi_arch && position_4de_recent_valid {
            if !range_section_active_4de
                || self.mode == 0
                || (output.speed_limit > 0. && output.speed_limit <= 30.)
            {
                self.clear_speed_zone();
            } else if output.speed_limit > 30. && output.speed_limit < 255. {
                self.speed_zone_active = true;
                self.speed_zone_speed = output.speed_limit;
            }
        } else if alt_navi_arch {
            self.clear_speed_zone();
        } else if position_seen {
            if !section || self.mode == 0 || (output.speed_limit > 0. && output.speed_limit <= 30.)
            {
                self.clear_speed_zone();
            } else if output.speed_limit > 30. && output.speed_limit < 255. {
                self.speed_zone_active = true;
                self.speed_zone_speed = output.speed_limit;
            }
        }
        let minimum = self.total_distance - 30.;
        self.events.retain(|event| {
            event.target >= minimum
                && (!controlled_access
                    || (event.kind != EventType::Bump
                        && !(event.kind == EventType::Camera && event.speed == 30.)))
        });
        let mut status_event = self.camera_event.clone().map(|cached| {
            self.events
                .iter()
                .find(|event| event.id == cached.id)
                .cloned()
                .unwrap_or(cached)
        });
        if self.wrapped {
            if status_event
                .as_ref()
                .is_some_and(|cached| !self.events.iter().any(|event| event.id == cached.id))
            {
                status_event = None;
            }
            if status_event.is_none() && camera {
                status_event = self
                    .events
                    .iter()
                    .find(|event| {
                        event.kind == EventType::Camera
                            && event.speed == camera_speed
                            && event.target > self.total_distance
                            && event.target
                                <= self.camera_status_target.unwrap_or(self.total_distance) + 40.
                    })
                    .cloned();
            }
            self.camera_event = status_event;
        } else if camera {
            if let Some(cached) = &status_event {
                if cached.speed != camera_speed {
                    self.events.retain(|event| event.id != cached.id);
                    status_event = None;
                }
            }
            if status_event.is_none() {
                status_event = self
                    .events
                    .iter()
                    .find(|event| {
                        event.kind == EventType::Camera
                            && event.speed == camera_speed
                            && event.target >= self.total_distance - 30.
                            && event.target
                                <= self.camera_status_target.unwrap_or(self.total_distance) + 40.
                    })
                    .cloned();
            }
            self.camera_event = status_event;
        } else if let Some(cached) = status_event {
            self.events.retain(|event| event.id != cached.id);
            self.camera_event = None;
        }
        let bump = self.events.iter().find(|event| {
            event.target > self.total_distance
                && event.kind == EventType::Bump
                && !event.cancelled
                && (!alt_navi_arch
                    || self.gv80_bump_event_allowed(
                        event,
                        input.v_ego,
                        controlled_access,
                        output.speed_limit,
                    ))
        });
        if let Some(event) = bump {
            output.bump_distance = event.target - self.total_distance;
        }
        let has_bump = bump.is_some();
        if self.speed_zone_active
            && !self.wrapped
            && !position_seen
            && !position_4de_recent_valid
            && !camera
        {
            self.clear_speed_zone();
        }
        if self.school_active
            && ((self.school_uses_status && (!camera || output.speed_limit != 30.))
                || self.total_distance - self.school_start_distance >= 1000.)
        {
            self.clear_school();
        }
        if self.school_control && self.school_active && !controlled_access {
            output.school_zone = true;
            output.speed_limit = 30.;
            if self.mode != 0 {
                output.active = true;
                output.speed = 30.;
            }
            return Ok(false);
        }
        if self.mode != 0 && self.speed_zone_active {
            output.active = true;
            output.section_active = true;
            output.speed = self.speed_zone_speed;
        }
        let target = if self.wrapped || alt_navi_arch {
            if camera {
                self.camera_event.clone()
            } else {
                None
            }
        } else if camera {
            self.camera_event.clone()
        } else {
            self.events
                .iter()
                .find(|event| event.kind == EventType::Camera && event.target > self.total_distance)
                .cloned()
        };
        let mut has_camera = false;
        if let Some(event) = target {
            self.camera_target = Some(event.target);
            output.speed_limit = event.speed;
            output.active = true;
            if output.speed <= 0. {
                output.speed = event.speed;
            }
            has_camera = true;
        }
        if has_bump {
            output.active = true;
        }
        Ok(has_camera)
    }

    fn handle_profile(
        &mut self,
        data: &super::Values,
        timestamp: u64,
        output: &Output,
        camera: bool,
        controlled_access: bool,
        from_4b8: bool,
    ) -> Result<(), Error> {
        let profile = Profile::decode(data)?;
        self.handle_decoded_profile(
            profile,
            timestamp,
            output,
            camera,
            controlled_access,
            from_4b8,
        );
        Ok(())
    }

    fn handle_decoded_profile(
        &mut self,
        profile: Profile,
        timestamp: u64,
        output: &Output,
        camera: bool,
        controlled_access: bool,
        from_4b8: bool,
    ) {
        if from_4b8
            && self.gv80_navi
            && profile.profile_type == 16
            && profile.value == 8
            && (1..=2500).contains(&profile.offset)
            && (profile.path == 0 || profile.path == self.route_path.unwrap_or(8))
            && timestamp > self.route_reset_timestamp
        {
            self.gv80_tollgate_target = Some(self.total_distance + f64::from(profile.offset));
        }
        if profile.profile_type == 16
            && !self.wrapped
            && timestamp > self.route_reset_timestamp
            && self.profile_on_active_path(profile)
        {
            self.camera_policy.add_preview(
                profile.value,
                f64::from(profile.offset),
                self.total_distance,
            );
        }
        if let Some((kind, speed, subtype)) = profile.classify() {
            if timestamp > self.route_reset_timestamp {
                match kind {
                    EventType::SpeedZone => {
                        if !self.wrapped {
                            if !self.is_alt_legacy_navi_arch()
                                && self.profile_allowed(EventType::Camera, profile)
                                && speed > 30.
                            {
                                self.speed_zone_active = true;
                                self.speed_zone_speed = speed;
                            }
                            if self.school_control {
                                if speed == 30.
                                    && camera
                                    && output.speed_limit == 30.
                                    && !controlled_access
                                {
                                    self.school_active = true;
                                    self.school_start_distance = self.total_distance;
                                    self.school_uses_status = true;
                                } else {
                                    self.clear_school();
                                }
                            }
                        }
                    }
                    EventType::Camera | EventType::Bump => {
                        if self.profile_allowed(kind, profile)
                            && (!controlled_access
                                || (kind != EventType::Bump
                                    && !(kind == EventType::Camera && speed == 30.)))
                        {
                            self.add_event(kind, speed, subtype, profile.offset);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::wire::{values, Values};

    fn position_input<'a>(position: &'a Values, ts: u64) -> Input<'a> {
        Input {
            position: Some(position),
            position_timestamp: ts,
            last_update: ts,
            metric: true,
            ..Input::default()
        }
    }

    #[test]
    fn ev4_position_boot_sentinel_510_does_not_trigger_speed_zone() {
        for (raw_avg, expected) in [(0., false), (80., true), (255., true), (256., false), (510., false), (511., false)] {
            let mut navigation = Navigation::with(false, true, 3., 1, false);
            let pos = values(&[("POS_RANGE_AVG_SPEED", raw_avg)]);
            let mut output = Output {
                speed_limit: 80.,
                ..Output::default()
            };
            navigation
                .update_events(&position_input(&pos, 1_000_000_000), &mut output, false)
                .expect("update");
            assert_eq!(output.section_active, expected, "POS_RANGE_AVG_SPEED={raw_avg}");
            assert_eq!(
                navigation.speed_zone_active, expected,
                "POS_RANGE_AVG_SPEED={raw_avg}"
            );
        }
    }

    fn encode_prolong_slot(value: u32, offset: u32, path: u8, profile_type: u8) -> [u8; 8] {
        let raw = u64::from(value)
            | (u64::from(offset & 0x1fff) << 32)
            | (u64::from(path & 0x3f) << 48)
            | (u64::from(profile_type & 0x1f) << 54);
        raw.to_le_bytes()
    }

    #[test]
    fn ev4_profile_slot1_and_active_path_filter_match_source_modes() {
        // Slot 0 carries an unrelated profile; slot 1 carries a speed bump (value=6) on path 8.
        let slot0 = values(&[
            ("PROLONG_VALUE", 0.),
            ("PROLONG_OFFSET", 8191.),
            ("PROLONG_PATH_INDEX", 8.),
            ("PROLONG_PROFILE_TYPE", 31.),
        ]);
        let bump_path8 = encode_prolong_slot(6, 150, 8, 16);
        let bump_path9 = encode_prolong_slot(6, 120, 9, 16);
        let bump_path63 = encode_prolong_slot(6, 100, 63, 16);

        // Mode 1: accepts MPP mainline path=8 bump in slot 1, rejects off-path branch path=9 and path=63.
        for (slot1, expected_dist) in [(bump_path8, 150.), (bump_path9, 0.), (bump_path63, 0.)] {
            let mut nav = Navigation::with(false, true, 3., 1, false);
            let mut output = Output::default();
            let input = Input {
                profile: Some(&slot0),
                profile_timestamp: 1_000_000_000,
                profile_slot1_raw: Some(slot1),
                last_update: 1_000_000_000,
                metric: true,
                ..Input::default()
            };
            nav.update_events(&input, &mut output, false).unwrap();
            assert_eq!(output.bump_distance, expected_dist);
        }

        // Mode 2: blocks bumps without calculated_route=1, accepts when route_state=1 matches path=8.
        let mut nav = Navigation::with(false, true, 3., 2, false);
        let mut output = Output::default();
        let input_no_route = Input {
            profile: Some(&slot0),
            profile_timestamp: 1_000_000_000,
            profile_slot1_raw: Some(bump_path8),
            last_update: 1_000_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_no_route, &mut output, false).unwrap();
        assert_eq!(output.bump_distance, 0.);

        nav.route_state = 1;
        nav.route_path = Some(8);
        nav.segment_timestamp = 2_000_000_000;
        let input_route = Input {
            profile: Some(&slot0),
            profile_timestamp: 2_000_000_000,
            profile_slot1_raw: Some(bump_path8),
            last_update: 2_000_000_000,
            metric: true,
            ..Input::default()
        };
        nav.update_events(&input_route, &mut output, false).unwrap();
        assert_eq!(output.bump_distance, 150.);
    }
}
