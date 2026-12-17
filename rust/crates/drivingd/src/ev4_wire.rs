use super::*;
use openpilot_desire::ev4::{Exit, Road, Track};
fn track(v: radar_state::lead_data::Reader<'_>, cut_in: bool) -> Track {
    Track {
        distance: v.get_d_rel().into(),
        relative: v.get_v_rel().into(),
        path: v.get_d_path().into(),
        y: v.get_y_rel().into(),
        radar: v.get_radar(),
        radar_track_id: v.get_radar_track_id(),
        cut_in,
    }
}
fn include_lane_lead(extent: &mut f64, side: usize, distance: f64, y: f64) {
    let lateral = if side == 0 { y } else { -y };
    if (-60.0..=120.0).contains(&distance) && (1.8..=14.0).contains(&lateral) {
        *extent = extent.max(lateral);
    }
}

pub(super) fn road(
    ev4: bool,
    c: car_state::Reader<'_>,
    m: model_data_v2::Reader<'_>,
    n: carrot_man::Reader<'_>,
    r: radar_state::Reader<'_>,
) -> Result<Road, Error> {
    let cruise = c.get_cruise_state()?;
    let v = c.get_v_cruise();
    let lead = r.get_lead_one()?;
    let err = r.get_radar_errors()?;
    let gps = c.get_vehicle_gps()?;
    let heading = if gps.get_valid() {
        gps.get_heading_valid()
            .then(|| f64::from(gps.get_heading_deg()))
    } else {
        n.get_position_heading_valid()
            .then(|| f64::from(n.get_x_pos_angle()))
    };
    let gps = if gps.get_valid() {
        Some([gps.get_latitude(), gps.get_longitude()])
    } else if n.get_position_source()?.to_str()? != "none" {
        Some([f64::from(n.get_x_pos_lat()), f64::from(n.get_x_pos_lon())])
    } else {
        None
    };
    let mut radar_lane_extent = [0.0_f64; 2];
    let mut tracks = [Vec::new(), Vec::new()];
    for (side, lists, single) in [
        (
            0,
            [r.get_leads_left()?, r.get_leads_left2()?],
            r.get_lead_left()?,
        ),
        (
            1,
            [r.get_leads_right()?, r.get_leads_right2()?],
            r.get_lead_right()?,
        ),
    ] {
        for list in lists {
            for obj in list
                .iter()
                .filter(|v| v.get_status())
                .map(|v| track(v, false))
            {
                include_lane_lead(&mut radar_lane_extent[side], side, obj.distance, obj.y);
                tracks[side].push(obj);
            }
        }
        if single.get_status() {
            tracks[side].push(track(single, false));
        }
    }
    for v in r
        .get_leads_cut_in()?
        .iter()
        .chain(std::iter::once(r.get_lead_cut_in_risk()?))
        .filter(|v| v.get_status())
    {
        let t = track(v, true);
        if t.path > 1. || t.y > 1. {
            tracks[0].push(t);
        }
        if t.path < -1. || t.y < -1. {
            tracks[1].push(t);
        }
    }
    let mut vision = Vec::new();
    for v in m.get_leads_v3()?.iter().filter(|v| v.get_prob() >= 0.35) {
        let (x, y, s) = (v.get_x()?, v.get_y()?, v.get_v()?);
        if x.len() > 0 && y.len() > 0 {
            vision.push([
                x.get(0).into(),
                y.get(0).into(),
                if s.len() > 0 { s.get(0) } else { c.get_v_ego() }.into(),
            ]);
        }
    }
    let j = if matches!(c.get_vehicle_navi_junction_type(), 1 | 2) {
        (
            c.get_vehicle_navi_junction_type(),
            c.get_vehicle_navi_junction_distance(),
        )
    } else {
        (
            n.get_vehicle_navi_junction_type(),
            n.get_vehicle_navi_junction_distance() as f32,
        )
    };
    let desc = n.get_sz_sdi_descr()?.to_str()?;
    let (lane, count, mapped) = (
        c.get_vehicle_navi_current_lane(),
        c.get_vehicle_navi_lane_count(),
        c.get_vehicle_navi_mapped_lane_count(),
    );
    let count = if mapped == 0 {
        count
    } else {
        count.min(mapped)
    };
    let junction_lane = c.get_vehicle_navi_junction_lane();
    let side = c.get_vehicle_navi_junction_side();
    let right_of_car = side == 2 && junction_lane == 0
        || matches!(side, 0 | 2) && lane < junction_lane && junction_lane <= count;
    let cap = n.get_desired_speed();
    let source = n.get_desired_source()?.to_str()?;
    let capped = matches!(source, "route" | "vturn" | "hda_curve" | "hda_ramp")
        || (ev4 && matches!(source, "hda" | "cam" | "hda_section" | "section" | "school"));
    Ok(Road {
        md_mono_time: r.get_md_mono_time(),
        speed_cap: ((1..=250).contains(&cap) && capped).then_some(f64::from(cap) / 3.6),
        pedal: c.get_brake_pressed() || c.get_gas_pressed(),
        relative: lead.get_v_rel().into(),
        lead_path: lead.get_d_path().into(),
        mainline: c.get_vehicle_navi_mainline(),
        mainline_clear: c.get_vehicle_navi_mainline()
            && 1 < lane
            && lane < count
            && matches!(c.get_vehicle_navi_junction_type(), 1 | 2)
            && !c.get_vehicle_navi_curve_is_ramp()
            && right_of_car
            && matches!(c.get_vehicle_navi_turn_info(), -1 | 9)
            && !c.get_vehicle_navi_turn_distance_unconfirmed()
            && matches!(n.get_x_turn_info(), -1 | 9)
            && matches!(
                n.get_atc_type()?.to_str()?,
                "" | "none" | "none prepare" | "straight" | "straight prepare"
            ),
        guidance: openpilot_desire::ev4::route::Guidance {
            external: n.get_external_route_active(),
            suggested: n.get_atc_recommended_lane_mask(),
            lanes: n.get_atc_lane_count(),
            mapped: c.get_vehicle_navi_mapped_lane_count(),
            hold: c.get_vehicle_navi_fork_lane_hold(),
            fork_lane: c.get_vehicle_navi_fork_lane(),
            turn: c.get_vehicle_navi_turn_info(),
            distance: c.get_vehicle_navi_turn_distance(),
            stamp: c.get_vehicle_navi_stock_tbt_mono_time(),
            confirmed: c.get_vehicle_navi_mainline()
                && c.get_vehicle_navi_turn_source() == 1
                && !c.get_vehicle_navi_turn_distance_unconfirmed(),
            opening_mono_time: c.get_vehicle_navi_fork_lane_opening_mono_time(),
        },
        lat_enabled: c.get_lat_enabled(),
        city_signal_valid: c.get_city_signal_inputs_valid(),
        city_signal_sent: c.get_city_signal_sent_request(),
        turn_source: c.get_vehicle_navi_turn_source(),
        controlled: c.get_vehicle_navi_controlled_access_road()
            || c.get_vehicle_navi_curve_road_allowed()
            || c.get_navi_motorway(),
        prohibited: c.get_navi_tunnel() || c.get_navi_roundabout(),
        junction: c.get_vehicle_navi_frw_info() > 0
            || (matches!(j.0, 1 | 2) && (0.0..=500.).contains(&j.1)),
        merge_from_left: c.get_vehicle_navi_junction_type() == 2
            && c.get_vehicle_navi_junction_side() == 1,
        junction_side: c.get_vehicle_navi_junction_side(),
        junction_distance: c.get_vehicle_navi_junction_distance().into(),
        is_exit: c.get_vehicle_navi_junction_type() == 1,
        exits: c
            .get_vehicle_navi_exit_points()?
            .iter()
            .map(|p| Exit {
                source: p.get_source(),
                side: p.get_side(),
                distance: p.get_distance().into(),
                length: p.get_length().into(),
            })
            .collect(),
        gps,
        heading,
        bus_zone: n.get_x_spd_dist() > 0
            && (n.get_x_spd_type() == 9 || desc.contains("버스전용") || desc.contains("Bus-only")),
        lane: c.get_vehicle_navi_current_lane(),
        count: c.get_vehicle_navi_lane_count(),
        stock: n.get_vehicle_navi_atc_active(),
        radar_lane_extent,
        legacy_blind: [false; 2],
        vision_blind: [c.get_left_blindspot_onnx(), c.get_right_blindspot_onnx()],
        oem_blind: [c.get_left_blindspot_oem(), c.get_right_blindspot_oem()],
        rear_lateral: [
            c.get_left_rear_lat_dist().into(),
            c.get_right_rear_lat_dist().into(),
        ],
        rear_available: c.get_tbt_rear_inputs_available(),
        // The schema has only tbtRightRearBlocked. Left OEM BSD is
        // already in oem_blind, not a second independent TBT warning.
        rear_block: [false, c.get_tbt_right_rear_blocked()],
        rear: [
            c.get_left_rear_long_dist().into(),
            c.get_right_rear_long_dist().into(),
        ],
        front: [
            c.get_left_long_dist().into(),
            c.get_right_long_dist().into(),
        ],
        cruise: cruise.get_enabled(),
        set_speed: if v > 0. && v <= 250. {
            f64::from(v) / 3.6
        } else {
            cruise.get_speed().into()
        },
        lead: lead.get_status(),
        radar: lead.get_radar(),
        id: lead.get_radar_track_id().into(),
        distance: lead.get_d_rel().into(),
        speed: lead.get_v_lead().into(),
        accel: lead.get_a_lead_k().into(),
        radar_valid: !(err.get_can_error()
            || err.get_radar_fault()
            || err.get_wrong_config()
            || err.get_radar_unavailable_temporary()),
        tracks,
        vision,
        turn_display_type: c.get_vehicle_navi_turn_display_type(),
        curve_route_state: c.get_vehicle_navi_curve_route_state(),
        isolated_right_fork: c.get_vehicle_navi_isolated_right_fork(),
        road_limit_speed: n.get_n_road_limit_speed(),
        controlled_access_or_motorway: c.get_vehicle_navi_controlled_access_road()
            || c.get_navi_motorway(),
    })
}
