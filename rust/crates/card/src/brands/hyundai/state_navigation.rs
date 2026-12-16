use super::{
    navigation::{Input, Output},
    parser_inputs::Channel,
    state::State,
    state_fields::{float32, timestamp},
    wire::Values,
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
    Ok(NavigationData {
        hda: state.inputs.captured("hda_info_4a3")?,
        position: state.inputs.captured("navi_position_4b4")?,
        segment: state.inputs.captured("navi_segment_4b9")?,
        // PV5 only: 0x099 feeds the curve route state, never the camera route filter (source does the same).
        curve_segment: state.inputs.captured("navi_curve_segment_099")?,
        profile: state.inputs.captured("navi_profile_4be")?,
        profile_4b8: state.inputs.captured("navi_profile_4b8")?,
        status: state.inputs.captured("navi_status_380")?,
        proshort: state.inputs.captured("navi_proshort_094")?,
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
        proshort_timestamp: timestamp(
            state,
            Channel::Pt,
            if wrapped_or_ev4 {
                "CANFD_NAVI_PROSHORT_094"
            } else {
                "NEW_MSG_4BA"
            },
            None,
        ),
        proshort_4b7_timestamp: timestamp(state, Channel::Pt, "NEW_MSG_4B7", None),
        ramp_timestamp: timestamp(state, Channel::Pt, "CANFD_NAVI_RAMP_098", None),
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

pub fn update(
    state: &mut State,
    mut ret: car_state::Builder<'_>,
    camera: bool,
    canfd: bool,
    accel_rising: bool,
) -> Result<(), Error> {
    let blinkers = {
        let reader = ret.reborrow_as_reader();
        [reader.get_left_blinker(), reader.get_right_blinker()]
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
        ret.set_vehicle_navi_curve_distance(float32(output.curve.distance)?);
        ret.set_vehicle_navi_curve_speed(float32(output.curve.speed)?);
        ret.set_vehicle_navi_curve_curvature(float32(output.curve.curvature)?);
        ret.set_vehicle_navi_curve_route_active(output.curve.route_active);
        ret.set_vehicle_navi_curve_route_state(output.curve.route_state);
        ret.set_vehicle_navi_curve_target_speed(float32(output.curve.target_speed)?);
        ret.set_vehicle_navi_curve_is_ramp(output.curve.is_ramp);
        if state.navigation.ev4 {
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
        } else {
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
}
