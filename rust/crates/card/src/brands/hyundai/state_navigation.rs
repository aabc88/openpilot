use super::{
    navigation::{
        curve::{
            CurveState, DecodedJunction, JunctionSource, RampContext, TbtAnchor, TbtTracker,
            HDA_TIMEOUT_NS, JUNCTION_MAX_DISTANCE, STUB_EXIT_BRANCH_TYPE, STUB_MERGE_BRANCH_TYPE,
        },
        Input, Output,
    },
    parser_inputs::{Channel, Inputs},
    state::State,
    state_fields::{float32, timestamp},
    wire::{get, Values},
    Error,
};
use openpilot_cereal::car_capnp::car_state;

pub struct NavigationData {
    hda: Option<Values>,
    position: Option<Values>,
    segment: Option<Values>,
    curve_segment: Option<Values>,
    profile: Option<Values>,
    profile_4b8: Option<Values>,
    status: Option<Values>,
    proshort: Option<Values>,
    proshort_4b7: Option<Values>,
    ramp: Option<Values>,
    ramp_4b0: Option<Values>,
    stub: Option<Values>,
    profile_timestamp: u64,
    profile_4b8_timestamp: u64,
    position_timestamp: u64,
    segment_timestamp: u64,
    hda_timestamp: u64,
    status_timestamp: u64,
    proshort_timestamp: u64,
    proshort_4b7_timestamp: u64,
    ramp_timestamp: u64,
    ramp_4b0_timestamp: u64,
    stub_timestamp: u64,
    proshort_4b7_size: usize,
    ramp_4b0_size: usize,
    blinkers: [bool; 2],
    last_update: u64,
    pt_timeout: bool,
    alt_timeout: bool,
    hda_size: usize,
    status_size: usize,
    metric: bool,
}

impl NavigationData {
    pub fn input(&self) -> Input<'_> {
        Input {
            hda: self.hda.as_ref(),
            position: self.position.as_ref(),
            segment: self.segment.as_ref(),
            curve_segment: self.curve_segment.as_ref(),
            profile: self.profile.as_ref(),
            profile_4b8: self.profile_4b8.as_ref(),
            status: self.status.as_ref(),
            proshort: self.proshort.as_ref(),
            proshort_4b7: self.proshort_4b7.as_ref(),
            ramp: self.ramp.as_ref(),
            ramp_4b0: self.ramp_4b0.as_ref(),
            stub: self.stub.as_ref(),
            profile_timestamp: self.profile_timestamp,
            profile_4b8_timestamp: self.profile_4b8_timestamp,
            position_timestamp: self.position_timestamp,
            segment_timestamp: self.segment_timestamp,
            hda_timestamp: self.hda_timestamp,
            status_timestamp: self.status_timestamp,
            proshort_timestamp: self.proshort_timestamp,
            proshort_4b7_timestamp: self.proshort_4b7_timestamp,
            ramp_timestamp: self.ramp_timestamp,
            ramp_4b0_timestamp: self.ramp_4b0_timestamp,
            stub_timestamp: self.stub_timestamp,
            proshort_4b7_size: self.proshort_4b7_size,
            ramp_4b0_size: self.ramp_4b0_size,
            blinkers: self.blinkers,
            last_update: self.last_update,
            pt_timeout: self.pt_timeout,
            alt_timeout: self.alt_timeout,
            hda_size: self.hda_size,
            status_size: self.status_size,
            metric: self.metric,
        }
    }
}

pub fn data(state: &State) -> Result<NavigationData, Error> {
    let wrapped_or_ev4 = state.navigation.wrapped || state.navigation.ev4;
    let ev4_curve_stamp = |name: &str, address: u32, size: usize| -> u64 {
        let ts = timestamp(state, Channel::Pt, name, None);
        let age = i128::from(state.inputs.pt.last_update) - i128::from(ts);
        if ts > 0
            && (0..=HDA_TIMEOUT_NS).contains(&age)
            && state.inputs.pt.raw.get(&address).map(Vec::len) == Some(size)
        {
            ts
        } else {
            0
        }
    };
    Ok(NavigationData {
        hda: state.inputs.captured("hda_info_4a3")?,
        position: state.inputs.captured("navi_position_4b4")?,
        segment: state.inputs.captured("navi_segment_4b9")?,
        // PV5 only: 0x099 feeds the curve route state, never the camera route filter (source does the same).
        curve_segment: state.inputs.captured("navi_curve_segment_099")?,
        profile: state.inputs.captured("navi_profile_4be")?,
        profile_4b8: state.inputs.captured("navi_profile_4b8")?,
        status: state.inputs.captured("navi_status_380")?,
        proshort: match state.inputs.captured("navi_proshort_094")? {
            Some(values) => Some(values),
            None if state.navigation.ev4 => state.inputs.captured("navi_proshort")?,
            None => None,
        },
        proshort_4b7: state.inputs.captured("navi_proshort_4b7")?,
        ramp: state.inputs.captured("navi_ramp_098")?,
        ramp_4b0: state.inputs.captured("navi_ramp_4b0")?,
        stub: state.inputs.captured("navi_stub_09a")?,
        profile_timestamp: timestamp(
            state,
            Channel::Pt,
            if wrapped_or_ev4 {
                "CANFD_NAVI_PROFILE_093"
            } else {
                "NEW_MSG_4BE"
            },
            None,
        ),
        // Legacy head units only (carrot a76e989f): PV5/EV4 carry the profile on 0x093.
        profile_4b8_timestamp: if wrapped_or_ev4 {
            0
        } else {
            timestamp(state, Channel::Pt, "NEW_MSG_4B8", None)
        },
        position_timestamp: timestamp(
            state,
            Channel::Pt,
            if state.navigation.ev4 {
                "CANFD_NAVI_POSITION_363"
            } else {
                "NEW_MSG_4B4"
            },
            None,
        ),
        segment_timestamp: timestamp(
            state,
            Channel::Pt,
            if wrapped_or_ev4 {
                "CANFD_NAVI_SEGMENT_099"
            } else {
                "NEW_MSG_4B9"
            },
            None,
        ),
        hda_timestamp: timestamp(
            state,
            Channel::Pt,
            if wrapped_or_ev4 {
                "CANFD_HDA_INFO_364"
            } else {
                "HDA_INFO_4A3"
            },
            None,
        ),
        status_timestamp: timestamp(state, Channel::Alt, "CANFD_NAVI_STATUS_380", None),
        proshort_timestamp: if state.navigation.ev4 {
            ev4_curve_stamp("CANFD_NAVI_PROSHORT_094", 0x094, 32)
        } else {
            timestamp(
                state,
                Channel::Pt,
                if wrapped_or_ev4 {
                    "CANFD_NAVI_PROSHORT_094"
                } else {
                    "NEW_MSG_4BA"
                },
                None,
            )
        },
        proshort_4b7_timestamp: timestamp(state, Channel::Pt, "NEW_MSG_4B7", None),
        ramp_timestamp: if state.navigation.ev4 {
            ev4_curve_stamp("CANFD_NAVI_RAMP_098", 0x098, 16)
        } else {
            timestamp(state, Channel::Pt, "CANFD_NAVI_RAMP_098", None)
        },
        ramp_4b0_timestamp: timestamp(state, Channel::Pt, "NEW_MSG_4B0", None),
        stub_timestamp: timestamp(
            state,
            Channel::Pt,
            if wrapped_or_ev4 {
                "CANFD_NAVI_STUB_09A"
            } else {
                "NEW_MSG_4BF"
            },
            None,
        ),
        proshort_4b7_size: state.inputs.pt.raw.get(&0x4B7).map_or(0, Vec::len),
        ramp_4b0_size: state.inputs.pt.raw.get(&0x4B0).map_or(0, Vec::len),
        blinkers: [false, false],
        last_update: state.inputs.pt.last_update,
        pt_timeout: state.inputs.pt.bus_timeout(),
        alt_timeout: state
            .inputs
            .alt
            .as_ref()
            .is_some_and(openpilot_can::parser::Parser::bus_timeout),
        hda_size: state.inputs.pt.raw.get(&0x364).map_or(0, Vec::len),
        status_size: state
            .inputs
            .alt
            .as_ref()
            .and_then(|parser| parser.raw.get(&0x380))
            .map_or(0, Vec::len),
        metric: state.metric,
    })
}

fn consume_ev4_stub_batch(
    inputs: &Inputs,
    curve: &mut CurveState,
    route_reset: u64,
    odometer: f64,
) {
    if !inputs.captures.contains_key("navi_stub_09a") && !inputs.captures.contains_key("navi_stub")
    {
        return;
    }
    let pt = &inputs.pt;
    let (Some(state), Some(msg)) = (pt.states.get(&0x9a), pt.dbc.messages.get(&0x9a)) else {
        return;
    };
    let signal_index = |name: &str| msg.signals.iter().position(|s| s.name == name);
    let Some(off_idx) = signal_index("STUB_OFFSET") else {
        return;
    };
    let count = state.all_values.get(off_idx).map_or(0, Vec::len);
    if msg.size != 24
        || count == 0
        || count > state.timestamps.len()
        || state.all_values.iter().any(|v| v.len() != count)
    {
        return;
    }
    let (Some(path_idx), Some(btype_idx), Some(ang_idx)) = (
        signal_index("STUB_PATH_INDEX"),
        signal_index("STUB_BRANCH_TYPE"),
        signal_index("STUB_TURN_ANGLE"),
    ) else {
        return;
    };
    let start = state.timestamps.len() - count;
    let floor = curve.stub_timestamp.max(route_reset);
    let mut latest = curve.stub_timestamp;
    for i in 0..count {
        let stamp = state.timestamps[start + i];
        let age = i128::from(pt.last_update) - i128::from(stamp);
        if stamp == 0 || !(0..=HDA_TIMEOUT_NS).contains(&age) || stamp <= floor {
            continue;
        }
        latest = latest.max(stamp);
        let btype = state.all_values[btype_idx][i].trunc() as i64;
        let kind = match u32::try_from(btype).ok() {
            Some(STUB_EXIT_BRANCH_TYPE) => 1,
            Some(STUB_MERGE_BRANCH_TYPE) => 2,
            _ => continue,
        };
        let path = state.all_values[path_idx][i].trunc() as i64;
        let offset = state.all_values[off_idx][i].trunc() as i64;
        if !(0..=(JUNCTION_MAX_DISTANCE as i64)).contains(&offset) || matches!(path, 0 | 63) {
            continue;
        }
        let Ok(path_index) = u8::try_from(path) else {
            continue;
        };
        if curve.path_index.is_some_and(|p| p != path_index) {
            continue;
        }
        let turn_angle = state.all_values[ang_idx][i];
        let side = if turn_angle > 0.0 {
            2
        } else if turn_angle < 0.0 {
            1
        } else {
            0
        };
        curve.add_junction(
            odometer,
            DecodedJunction {
                offset: offset as f64,
                path_index,
                kind,
                length: 0.0,
                lane: 0,
                side,
                source: JunctionSource::Stub,
            },
        );
    }
    curve.stub_timestamp = latest;
}

fn observe_ev4_tbt(
    inputs: &Inputs,
    tracker: &mut TbtTracker,
    odometer: f64,
    ret: car_state::Reader<'_>,
) -> Result<(bool, Option<TbtAnchor>), Error> {
    let pt = &inputs.pt;
    if ret.get_vehicle_navi_turn_source() != 1
        || !inputs.captures.contains_key("navi_tbt")
        || !inputs.message_fresh(
            Channel::Pt,
            "CANFD_NAVI_TBT_2A3",
            24,
            pt.last_update,
            2_000_000_000,
        )
        || !pt
            .raw
            .get(&0x2a3)
            .is_some_and(|d| d[3..8] == [0; 5] && d[22..24] == [0; 2])
    {
        tracker.reset();
        return Ok((false, None));
    }
    let v = inputs.values(Channel::Pt, "CANFD_NAVI_TBT_2A3")?;
    let icon = get(&v, "TBT_DISPLAY_TYPE")? as u8;
    let raw = get(&v, "TBT_DISTANCE_TURN_POINT")? as u32;
    let scale = get(&v, "TBT_SCALE")? as u8;
    let dec = get(&v, "TBT_DIST_DECIMAL")? as u8;
    let carplay = get(&v, "TBT_SIDE_STREET")? == 65535.;
    let stamp = pt
        .states
        .get(&0x2a3)
        .and_then(|s| s.timestamps.back().copied())
        .unwrap_or_default();
    let key = (carplay && scale == 0 && raw <= 100 && !matches!(icon, 0 | 2 | 3 | 8 | 9))
        .then_some((icon, raw));
    let fresh = stamp
        .checked_sub(tracker.stamp)
        .is_some_and(|dt| dt <= 2_000_000_000);
    if key != tracker.carplay_key || !fresh {
        let reused_distance = key.is_some()
            && tracker.carplay_key.is_some_and(|(_, d)| d == raw)
            && stamp > tracker.stamp
            && stamp - tracker.stamp <= 2_000_000_000;
        tracker.fork_distance_pending = reused_distance && matches!(icon, 0x93 | 0x95);
        tracker.confirm_after = if reused_distance {
            stamp + 150_000_000
        } else {
            0
        };
        tracker.carplay_key = key;
    }
    tracker.stamp = stamp;
    let pending = key.is_some() && (tracker.fork_distance_pending || stamp < tracker.confirm_after);
    let turn_info = ret.get_vehicle_navi_turn_info();
    if pending || turn_info < 0 {
        tracker.anchor = None;
        return Ok((pending, None));
    }
    let dist = if raw == 65535 {
        None
    } else {
        match scale {
            0 => Some(raw),
            1 if dec < 10 => Some(raw * 1000 + u32::from(dec) * 100),
            _ => None,
        }
    };
    let Some(dist) = dist else {
        tracker.anchor = None;
        return Ok((false, None));
    };
    let prev = tracker.anchor.filter(|a| a.3 == carplay);
    let next = (turn_info, ret.get_vehicle_navi_turn_display_type(), dist, carplay);
    if prev != Some(next) {
        tracker.anchor = Some(next);
        tracker.odometer = odometer;
    }
    Ok((false, tracker.anchor.map(|k| (k, tracker.odometer))))
}

pub fn update(
    state: &mut State,
    mut ret: car_state::Builder<'_>,
    camera: bool,
    canfd: bool,
    accel_rising: bool,
) -> Result<(), Error> {
    let (blinkers, yaw_rate) = {
        let reader = ret.reborrow_as_reader();
        (
            [reader.get_left_blinker(), reader.get_right_blinker()],
            f64::from(reader.get_yaw_rate()),
        )
    };
    let mut data = data(state)?;
    data.blinkers = blinkers;
    let input = data.input();
    let changed = state.navigation.refresh(&state.settings)?;
    if canfd && state.navigation.params_counter == 0 {
        state.navigation_config = super::navigation::policy::Config::read(
            &state.settings,
            &mut state.navigation.camera_policy,
        )?;
    }
    let mut output = Output {
        speed_limit: f64::from(ret.reborrow_as_reader().get_speed_limit()),
        ..Output::default()
    };
    let warning = (camera, output.speed_limit);
    let camera = if canfd {
        state
            .navigation
            .update_events(&input, &mut output, camera)?
            || camera
    } else {
        camera
    };
    let context = super::navigation::policy::Context {
        accel_rising,
        gas_tap: if canfd {
            state
                .navigation_policy
                .gas_tap(ret.reborrow_as_reader().get_gas_pressed())
        } else {
            false
        },
        engaged: state.speedcam_engaged,
        cruise_kph: state.speedcam_v_cruise,
        v_ego: f64::from(ret.reborrow_as_reader().get_v_ego()),
        cluster_ratio: f64::from(ret.reborrow_as_reader().get_v_clu_ratio()),
    };
    let camera = if canfd {
        let camera = state.navigation_policy.camera(
            &mut state.navigation,
            &output,
            camera,
            warning,
            context,
            &state.navigation_config,
        )?;
        state.navigation_policy.bump(
            &mut state.navigation,
            &mut output,
            context,
            &state.navigation_config,
        );
        camera
    } else {
        camera
    };
    let odometer = state.navigation.total_distance;
    let controlled_segment = if canfd && state.navigation.ev4 {
        if state.navigation.params_counter == 0 {
            state.navigation.ev4_guidance.roundabout_hold =
                state.settings.get_bool("RoundaboutLaneChangeHold")?;
            state.navigation.ev4_guidance.tunnel_hold =
                state.settings.get_bool("TunnelLaneChangeHold")?;
        }
        let recent = |stamp: u64, age: u64| {
            stamp > 0
                && input
                    .last_update
                    .checked_sub(stamp)
                    .is_some_and(|v| v <= age)
        };
        recent(input.position_timestamp, 1_000_000_000)
            && recent(state.navigation.segment_timestamp, 2_000_000_000)
            && state.navigation.route_state <= 1
            && matches!(
                state.navigation.ev4_guidance.road_class(odometer),
                Some(1 | 2)
            )
    } else {
        false
    };
    state.navigation.speed_limit(
        &mut output,
        &input,
        camera,
        f64::from(ret.reborrow_as_reader().get_v_ego()),
        changed,
    );
    if canfd {
        state.navigation_long_press = state.navigation_policy.decel_long_press(
            state.cruise_buttons.back().copied().unwrap_or(0),
            &state.navigation_config,
        );
        state.navigation_policy.section(
            &state.navigation,
            &mut output,
            context,
            state.navigation_long_press,
            &state.navigation_config,
        );
        state.speedcam_gas_tok_consumed = state.navigation_policy.gas_consumed;
    }
    ret.set_speed_limit(float32(output.speed_limit)?);
    ret.set_speed_limit_distance(float32(output.speed_limit_distance)?);
    if canfd {
        ret.set_speed_bump_distance(float32(output.bump_distance)?);
        ret.set_school_zone_active(output.school_zone);
        ret.set_vehicle_navi_active(output.active);
        ret.set_vehicle_navi_section_active(output.section_active);
        ret.set_vehicle_navi_speed(float32(output.speed)?);
        ret.set_vehicle_navi_available(output.available);
        if state.navigation.ev4 {
            ret.set_vehicle_navi_curve_route_active(output.curve.route_active);
            ret.set_vehicle_navi_curve_route_state(output.curve.route_state);
            let route_reset = state
                .navigation
                .route_reset_timestamp
                .max(state.navigation.curve.route_reset_timestamp);
            state.navigation.ev4_guidance.update(
                &state.inputs,
                &input,
                odometer,
                controlled_segment,
                route_reset,
                ret.reborrow(),
            )?;
            consume_ev4_stub_batch(
                &state.inputs,
                &mut state.navigation.curve,
                route_reset,
                odometer,
            );
            let (tbt_pending, tbt_anchor) = observe_ev4_tbt(
                &state.inputs,
                &mut state.navigation.curve.tbt_tracker,
                odometer,
                ret.reborrow_as_reader(),
            )?;
            let (tbt_turn_info, tbt_turn_distance) = {
                let reader = ret.reborrow_as_reader();
                if reader.get_vehicle_navi_turn_source() == 1 {
                    (
                        reader.get_vehicle_navi_turn_info(),
                        f64::from(reader.get_vehicle_navi_turn_distance()),
                    )
                } else {
                    (-1, 0.0)
                }
            };
            output.curve = state.navigation.curve.update_outputs_with_context(
                odometer,
                input.hda,
                input.hda_timestamp,
                input.last_update,
                RampContext {
                    is_ev4: true,
                    blinkers,
                    yaw_rate,
                    tbt_turn_info,
                    tbt_turn_distance,
                    tbt_pending,
                    tbt_anchor,
                },
            );
            ret.set_vehicle_navi_curve_distance(float32(output.curve.distance)?);
            ret.set_vehicle_navi_curve_speed(float32(output.curve.speed)?);
            ret.set_vehicle_navi_curve_curvature(float32(output.curve.curvature)?);
            ret.set_vehicle_navi_curve_route_active(output.curve.route_active);
            ret.set_vehicle_navi_curve_route_state(output.curve.route_state);
            ret.set_vehicle_navi_curve_target_speed(float32(output.curve.target_speed)?);
            ret.set_vehicle_navi_curve_is_ramp(output.curve.is_ramp);
        } else {
            ret.set_vehicle_navi_curve_distance(float32(output.curve.distance)?);
            ret.set_vehicle_navi_curve_speed(float32(output.curve.speed)?);
            ret.set_vehicle_navi_curve_curvature(float32(output.curve.curvature)?);
            ret.set_vehicle_navi_curve_route_active(output.curve.route_active);
            ret.set_vehicle_navi_curve_route_state(output.curve.route_state);
            ret.set_vehicle_navi_curve_target_speed(float32(output.curve.target_speed)?);
            ret.set_vehicle_navi_curve_is_ramp(output.curve.is_ramp);
            ret.set_vehicle_navi_curve_road_allowed(output.curve.road_allowed);
            ret.set_vehicle_navi_junction_type(output.curve.junction_type);
            ret.set_vehicle_navi_junction_side(output.curve.junction_side);
            ret.set_vehicle_navi_junction_distance(float32(output.curve.junction_distance)?);
            ret.set_vehicle_navi_junction_lane(output.curve.junction_lane);
            ret.set_vehicle_navi_frw_info(output.curve.frw_info);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brands::hyundai::{bus::CanBus, config::CarConfig, flags as f, state::CanSetup};
    use capnp::message::Builder;
    use openpilot_can::{Frame, Packet};
    use openpilot_params::Params;
    use std::path::Path;

    #[test]
    fn ev4_guidance_outputs_are_not_overwritten_by_curve_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let cfg = CarConfig {
            candidate: "KIA_EV4".into(),
            flags: f::CANFD | f::EV,
            ext_flags: 0,
            bsm: true,
            longitudinal: true,
            pcm: false,
            wheel_speed_factor: 1.,
            wheelbase: 2.756,
            steer_ratio: 16.,
            bus: CanBus {
                ecan: 0,
                acan: 1,
                cam: 2,
            },
            kick: false,
            kick_no_lever: false,
            kick_alt_stalk: false,
            kick_no_stock: false,
            classic_cgw: false,
        };
        let mut state = State::new(
            cfg,
            params,
            CanSetup {
                path: &path,
                fingerprints: &[],
                now_ns: 0,
            },
        )
        .unwrap();
        state
            .inputs
            .captures
            .insert("hda_info_4a3", (Channel::Pt, "CANFD_HDA_INFO_364"));
        state
            .inputs
            .captures
            .insert("navi_segment_4b9", (Channel::Pt, "CANFD_NAVI_SEGMENT_099"));
        state
            .inputs
            .captures
            .insert("navi_proshort", (Channel::Pt, "CANFD_NAVI_PROSHORT_094"));
        state
            .inputs
            .captures
            .insert("navi_stub", (Channel::Pt, "CANFD_NAVI_STUB_09A"));

        let now = 1_000_000_000u64;
        // HDA LinkClass=3 (JC), Frwinfo=2
        let mut hda = vec![0u8; 16];
        hda[8] = 3 | (2 << 3);
        // Segment route=1, path=8, road=1
        let mut seg = vec![0u8; 24];
        let seg_p: u64 = (8 << 13) | (1 << 22) | (1 << 24);
        seg[8..16].copy_from_slice(&seg_p.to_le_bytes());
        // Proshort taper kind=1 (exit), offset=200, length=100, lane=3 (raw=6)
        let mut proshort = vec![0u8; 32];
        let ps_p: u64 = 200 | (8 << 13) | (100 << 23) | (1 << 33) | (6 << 43) | (16 << 53);
        proshort[8..16].copy_from_slice(&ps_p.to_le_bytes());
        // Stub diverge (0x49), offset=250, path=8, angle=+22.5 deg (raw=16 -> side=2)
        let mut stub = vec![0u8; 24];
        let st_p: u64 = 250 | (8 << 13) | (0x49 << 24) | (16 << 40);
        stub[8..16].copy_from_slice(&st_p.to_le_bytes());

        state
            .inputs
            .update(&[Packet {
                mono_time: now,
                frames: vec![
                    Frame {
                        address: 0x364,
                        bus: 0,
                        data: hda,
                    },
                    Frame {
                        address: 0x099,
                        bus: 0,
                        data: seg,
                    },
                    Frame {
                        address: 0x094,
                        bus: 0,
                        data: proshort,
                    },
                    Frame {
                        address: 0x09a,
                        bus: 0,
                        data: stub,
                    },
                ],
            }])
            .unwrap();

        let mut msg = Builder::new_default();
        let mut ret = msg.init_root::<car_state::Builder>();
        update(&mut state, ret.reborrow(), false, true, false).unwrap();
        let r = ret.into_reader();
        assert!(r.get_vehicle_navi_curve_road_allowed());
        assert_eq!(r.get_vehicle_navi_frw_info(), 2);
        assert_eq!(r.get_vehicle_navi_junction_type(), 1);
        assert_eq!(r.get_vehicle_navi_junction_side(), 2);
        assert!((r.get_vehicle_navi_junction_distance() - 200.).abs() < 1e-3);
        assert_eq!(r.get_vehicle_navi_junction_lane(), 3);
        assert_eq!(r.get_vehicle_navi_turn_source(), 2);
    }

    fn crc16_fd(address: u32, data: &[u8]) -> u16 {
        let mut crc: u16 = 0;
        for byte in data
            .iter()
            .skip(2)
            .copied()
            .chain(address.to_le_bytes().into_iter().take(2))
        {
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc = crc.wrapping_shl(1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
            }
        }
        crc ^ match data.len() {
            8 => 0x5f29,
            16 => 0x041d,
            24 => 0x819d,
            32 => 0x9f5b,
            _ => 0,
        }
    }

    fn ev4_tbt_frame(icon: u8, raw_dist: u16, scale: u8, alive: u8) -> Frame {
        let mut data = vec![0u8; 24];
        data[2] = alive;
        data[8] = icon;
        data[12..14].copy_from_slice(&raw_dist.to_le_bytes());
        data[14] = scale & 0x0f;
        data[17] = 0xf0; // next_scale invalid
        data[20..22].copy_from_slice(&0xffffu16.to_le_bytes());
        let crc = crc16_fd(0x2a3, &data);
        data[0..2].copy_from_slice(&crc.to_le_bytes());
        Frame {
            address: 0x2a3,
            bus: 0,
            data,
        }
    }

    #[test]
    fn ev4_tbt_arms_ramp_curve_from_stub_burst_and_promotes_across_route_2() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let cfg = CarConfig {
            candidate: "KIA_EV4".into(),
            flags: f::CANFD | f::EV,
            ext_flags: 0,
            bsm: true,
            longitudinal: true,
            pcm: false,
            wheel_speed_factor: 1.,
            wheelbase: 2.756,
            steer_ratio: 16.,
            bus: CanBus {
                ecan: 0,
                acan: 1,
                cam: 2,
            },
            kick: false,
            kick_no_lever: false,
            kick_alt_stalk: false,
            kick_no_stock: false,
            classic_cgw: false,
        };
        let mut state = State::new(
            cfg,
            params,
            CanSetup {
                path: &path,
                fingerprints: &[],
                now_ns: 0,
            },
        )
        .unwrap();
        state
            .inputs
            .captures
            .insert("hda_info_4a3", (Channel::Pt, "CANFD_HDA_INFO_364"));
        state
            .inputs
            .captures
            .insert("navi_segment_4b9", (Channel::Pt, "CANFD_NAVI_SEGMENT_099"));
        state
            .inputs
            .captures
            .insert("navi_ramp_098", (Channel::Pt, "CANFD_NAVI_RAMP_098"));
        state
            .inputs
            .captures
            .insert("navi_stub_09a", (Channel::Pt, "CANFD_NAVI_STUB_09A"));
        state
            .inputs
            .captures
            .insert("navi_stub", (Channel::Pt, "CANFD_NAVI_STUB_09A"));
        state
            .inputs
            .captures
            .insert("navi_tbt", (Channel::Pt, "CANFD_NAVI_TBT_2A3"));

        // Tick 1: route=1/path=8, 0x098 JC loop at 360 m, 0x09A burst (0x49 diverge at 200 m
        // followed by trailing 0xA9 MPP frame), and 0x2A3 right fork (0x42) at 200 m.
        let t1 = 1_000_000_000u64;
        let mut hda_fork = vec![0u8; 16];
        hda_fork[8] = 1 | (2 << 3); // LinkClass=1, Frwinfo=2
        let mut seg_active = vec![0u8; 24];
        let seg_p: u64 = (8 << 13) | (1 << 22) | (1 << 24);
        seg_active[8..16].copy_from_slice(&seg_p.to_le_bytes());
        let mut ramp = vec![0u8; 16];
        let ramp_p: u64 = 360 | (9 << 13) | (5 << 23) | (528 << 33) | (1 << 53);
        ramp[8..16].copy_from_slice(&ramp_p.to_le_bytes());
        let mut stub_diverge = vec![0u8; 24];
        let st_p: u64 = 200 | (8 << 13) | (0x49 << 24) | (16 << 40);
        stub_diverge[8..16].copy_from_slice(&st_p.to_le_bytes());
        let mut stub_mpp = vec![0u8; 24];
        let mpp_p: u64 = 200 | (8 << 13) | (0xa9 << 24);
        stub_mpp[8..16].copy_from_slice(&mpp_p.to_le_bytes());

        state
            .inputs
            .update(&[Packet {
                mono_time: t1,
                frames: vec![
                    Frame {
                        address: 0x364,
                        bus: 0,
                        data: hda_fork.clone(),
                    },
                    Frame {
                        address: 0x099,
                        bus: 0,
                        data: seg_active,
                    },
                    Frame {
                        address: 0x098,
                        bus: 0,
                        data: ramp,
                    },
                    Frame {
                        address: 0x09a,
                        bus: 0,
                        data: stub_diverge,
                    },
                    Frame {
                        address: 0x09a,
                        bus: 0,
                        data: stub_mpp,
                    },
                    ev4_tbt_frame(0x42, 200, 0, 1),
                ],
            }])
            .unwrap();

        let mut msg1 = Builder::new_default();
        let mut ret1 = msg1.init_root::<car_state::Builder>();
        update(&mut state, ret1.reborrow(), false, true, false).unwrap();
        let r1 = ret1.into_reader();
        assert_eq!(r1.get_vehicle_navi_turn_source(), 1);
        assert_eq!(r1.get_vehicle_navi_turn_info(), 4);
        assert_eq!(r1.get_vehicle_navi_junction_type(), 1);
        assert_eq!(r1.get_vehicle_navi_junction_side(), 2);
        assert!(r1.get_vehicle_navi_curve_is_ramp());
        assert!(r1.get_vehicle_navi_curve_speed() > 0.0);

        // Tick 2: advance to 155 m, TBT counts down to 45 m (<= 60 m).
        let t2 = 2_000_000_000u64;
        state.navigation.total_distance = 155.0;
        state
            .inputs
            .update(&[Packet {
                mono_time: t2,
                frames: vec![
                    Frame {
                        address: 0x364,
                        bus: 0,
                        data: hda_fork,
                    },
                    ev4_tbt_frame(0x42, 45, 0, 2),
                ],
            }])
            .unwrap();

        let mut msg2 = Builder::new_default();
        let mut ret2 = msg2.init_root::<car_state::Builder>();
        update(&mut state, ret2.reborrow(), false, true, false).unwrap();
        let r2 = ret2.into_reader();
        assert!(r2.get_vehicle_navi_curve_is_ramp());
        assert_eq!(state.navigation.curve.tbt_exit_near_odom, Some(155.0));

        // Tick 3: horizon reset (route == 2) at 190 m promotes the armed 360 m loop curve.
        let t3 = 3_000_000_000u64;
        state.navigation.total_distance = 190.0;
        let mut hda_clear = vec![0u8; 16];
        hda_clear[8] = 1; // LinkClass=1, Frwinfo=0
        let mut seg_reset = vec![0u8; 24];
        let seg_reset_p: u64 = (2 << 22) | (1 << 24);
        seg_reset[8..16].copy_from_slice(&seg_reset_p.to_le_bytes());

        state
            .inputs
            .update(&[Packet {
                mono_time: t3,
                frames: vec![
                    Frame {
                        address: 0x364,
                        bus: 0,
                        data: hda_clear,
                    },
                    Frame {
                        address: 0x099,
                        bus: 0,
                        data: seg_reset,
                    },
                ],
            }])
            .unwrap();

        let mut msg3 = Builder::new_default();
        let mut ret3 = msg3.init_root::<car_state::Builder>();
        update(&mut state, ret3.reborrow(), false, true, false).unwrap();
        let r3 = ret3.into_reader();
        assert_eq!(r3.get_vehicle_navi_curve_route_state(), 2);
        assert!(r3.get_vehicle_navi_curve_is_ramp());
        assert!((f64::from(r3.get_vehicle_navi_curve_distance()) - 170.0).abs() < 1e-2);
    }
}
