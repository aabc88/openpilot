use super::{
    ccnc_display::{self, CcncDisplay, CcncInput, LANE_LINE_UNSEEN},
    cluster_fields,
    wire::{set, Values},
    Error,
};

#[cfg_attr(test, derive(Default))]
pub struct HudInput {
    pub frame: u32,
    pub ev4: bool,
    pub roundabout: bool,
    pub dm_alert: u8,
    pub enabled: bool,
    pub active: bool,
    pub main_enabled: bool,
    pub lat_enabled: bool,
    pub nav_active: bool,
    pub navi_available: bool,
    pub hdp_use: i32,
    pub set_speed: f64,
    pub gap: f64,
    pub lead_visible: bool,
    pub lead_distance: f64,
    pub paddle: bool,
    pub paddle_mode: i32,
    pub hda_mode: f64,
    pub steering_angle: f64,
    pub soft_hold: u8,
    pub trailer: bool,
    pub lane_check: i32,
    pub lane_lines: [i16; 2],
    pub lane_visible: [bool; 2],
    pub lane_depart: [bool; 2],
    /// carrot 6a9225b5: KIA_PV5 camera's own fresh lane-line display states.
    pub stock_lane_lines: Option<[Option<f64>; 2]>,
    pub change_available: [bool; 2],
    pub blindspot: [bool; 2],
    pub blinker: [bool; 2],
    pub desire: u16,
    pub standstill: bool,
    /// CcncClusterDisplay / CcncTrafficBackground inputs (carrot PR580).
    pub ccnc: CcncInput,
}

pub fn hud(data: &mut Values, i: &HudInput, display: &mut CcncDisplay) -> Result<(), Error> {
    let stock = data.clone();
    let hdp = match i.hdp_use {
        1 => i.enabled && i.nav_active,
        2 => i.enabled,
        _ => false,
    };
    let ccnc = &i.ccnc;
    // Steering pauses at standstill; keep the steering/lane-change icons as if
    // it were active.
    let lat_icon = i.active || (i.enabled && i.lat_enabled && i.standstill);
    // EV4's Python 0x161 sender encodes these fields unconditionally.
    // Keep the independent popup, sound and other message options untouched.
    let lane_and_gap = i.ev4 || ccnc.display;
    let traffic_state = if i.ev4 || ccnc.traffic_background {
        display.traffic_state(ccnc.traffic_state, i.frame)
    } else {
        0
    };
    set(
        data,
        &[
            (
                "SETSPEED",
                if i.main_enabled {
                    if hdp {
                        6.
                    } else if i.enabled {
                        3.
                    } else {
                        1.
                    }
                } else {
                    0.
                },
            ),
            (
                "SETSPEED_HUD",
                if i.main_enabled {
                    if hdp {
                        5.
                    } else if i.enabled {
                        3.
                    } else {
                        1.
                    }
                } else {
                    0.
                },
            ),
            ("vSetDis", (i.set_speed + 0.5).trunc()),
            // Real gap bars under the HDP colors too.
            ("DISTANCE", i.gap),
            (
                "DISTANCE_LEAD",
                if i.lead_visible {
                    if i.enabled {
                        2.
                    } else if i.main_enabled || lane_and_gap {
                        1.
                    } else {
                        0.
                    }
                } else {
                    0.
                },
            ),
            (
                "DISTANCE_CAR",
                if hdp {
                    3.
                } else if i.enabled {
                    2.
                } else if i.main_enabled {
                    1.
                } else {
                    0.
                },
            ),
            (
                "DISTANCE_SPACING",
                if hdp && i.gap != 4. {
                    // HDP spacing style for gaps 1-3.
                    3.
                } else if hdp {
                    5.
                } else if i.enabled {
                    1.
                } else {
                    0.
                },
            ),
            (
                "BACKGROUND",
                ccnc_display::traffic_background(traffic_state).unwrap_or_else(|| {
                    if i.ev4 && i.roundabout {
                        return 6.;
                    }
                    background(
                        i.enabled,
                        i.active,
                        i.paddle,
                        i.paddle_mode,
                        [1, 2].contains(&i.desire),
                    )
                }),
            ),
            ("CENTERLINE", if i.hda_mode > 0. { 1. } else { 0. }),
            (
                "CAR_CIRCLE",
                if hdp {
                    2.
                } else if i.enabled {
                    1.
                } else {
                    0.
                },
            ),
            (
                "NAV_ICON",
                if i.nav_active || i.navi_available {
                    if i.enabled {
                        2.
                    } else if i.main_enabled {
                        1.
                    } else {
                        0.
                    }
                } else {
                    0.
                },
            ),
            (
                "HDA_ICON",
                if hdp {
                    5.
                } else if i.enabled {
                    2.
                } else if i.main_enabled {
                    1.
                } else {
                    0.
                },
            ),
            (
                "LFA_ICON",
                if hdp {
                    5.
                } else if lat_icon {
                    2.
                } else if i.lat_enabled {
                    1.
                } else {
                    0.
                },
            ),
            (
                "LKA_ICON",
                if lat_icon {
                    4.
                } else if i.lat_enabled {
                    3.
                } else {
                    0.
                },
            ),
            ("FCA_ALT_ICON", 0.),
        ],
    );
    if lane_and_gap {
        // Blue when engaged, white otherwise; the ring marks the gap
        // openpilot keeps while engaged, else the stock value stays.
        data.insert(
            "TARGET".into(),
            if i.lead_visible {
                if i.enabled {
                    1.
                } else {
                    3.
                }
            } else {
                0.
            },
        );
        if i.enabled && ccnc.desired_distance > 0. {
            data.insert(
                "TARGET_DISTANCE".into(),
                ccnc.desired_distance.clamp(0.1, 204.5),
            );
        }
    } else {
        data.insert(
            "TARGET".into(),
            if i.lead_visible && i.enabled { 1. } else { 0. },
        );
        data.insert("TARGET_DISTANCE".into(), i.lead_distance);
    }
    cluster_fields::hide_alerts(data, true, i.soft_hold, i.trailer)?;
    if ccnc.display {
        display.alerts(data, ccnc, i.enabled, i.frame)?;
    }
    display.gap_popup(data, hdp, i.gap, i.frame)?;
    cluster_fields::driver_monitoring_alert(data, i.dm_alert, &stock)?;
    // An unseen line is drawn as nothing (14), a dashed camera line dashed.
    let lane_display = i.lane_lines.map(|raw| {
        !ccnc.lane_wip_car && (lane_and_gap || (ccnc.markings.is_some() && raw.div_euclid(10) == 0))
    });
    let mut seen = i.lane_visible;
    for (index, seen) in seen.iter_mut().enumerate() {
        if lane_display[index] {
            // Hide only when both miss: the model drops all lines for 2-3 s
            // mid lane change, the camera drops them in 26% of stops.
            let unseen = ccnc
                .lane_probs
                .is_some_and(|probs| display.lane_unseen(index, probs[index], i.frame));
            *seen = *seen && (!unseen || i.lane_lines[index].div_euclid(10) > 0);
        }
    }
    cluster_fields::lane_lines(data, (i.steering_angle, i.active, 0));
    for (side, index) in [("LEFT", 0), ("RIGHT", 1)] {
        let color = if i.change_available[index] { 6. } else { 2. };
        let warn = if i.lane_check >= 1 {
            !matches!(i.lane_lines[index].rem_euclid(10), 0 | 5)
        } else {
            i.lane_lines[index].div_euclid(10) == 2
        };
        let color = if warn || i.blindspot[index] {
            4.
        } else {
            color
        };
        let color = if !i.trailer && i.lane_lines[index].div_euclid(10) == 0 {
            let changing =
                i.blinker.contains(&true) || matches!(i.desire, 3 | 4) || ccnc.lane_change_active;
            display.paint_lane(index, color, i.frame, changing, ccnc)
        } else {
            color
        };
        let lane = if i.trailer {
            if i.lane_visible[index] {
                2.
            } else {
                0.
            }
        } else if i.lane_depart[index] {
            if (i.frame / 50).is_multiple_of(2) {
                4.
            } else {
                1.
            }
        } else if let Some(stock) = i
            .stock_lane_lines
            .and_then(|lines| lines[index])
            .filter(|stock| color == 2. || *stock == 4.)
        {
            // Departure/BSD/boundary and availability colors win; the camera's
            // orange also beats the green availability cue (carrot 6a9225b5).
            stock
        } else if lane_display[index] {
            // An orange warning line stays.
            if seen[index] || color == 4. {
                ccnc_display::dashed_lane_line(color, i.lane_lines[index], ccnc.non_dbc_car)
            } else {
                LANE_LINE_UNSEEN
            }
        } else if i.lane_visible[index] {
            color
        } else {
            0.
        };
        data.insert(
            std::sync::Arc::<str>::from(format!("LANELINE_{side}")),
            lane,
        );
        data.insert(
            std::sync::Arc::<str>::from(format!("LCA_{side}_ARROW")),
            if i.blinker[index] { 2. } else { 0. },
        );
        data.insert(
            std::sync::Arc::<str>::from(format!("LCA_{side}_ICON")),
            if lat_icon {
                if i.trailer || i.blindspot[index] {
                    1.
                } else {
                    2.
                }
            } else {
                0.
            },
        );
        let desire = match index {
            0 => matches!(i.desire, 1 | 3),
            1 => matches!(i.desire, 2 | 4),
            _ => false,
        };
        data.insert(
            std::sync::Arc::<str>::from(format!("LANE_{side}")),
            if !i.trailer && desire { 1. } else { 0. },
        );
    }
    if lane_and_gap {
        ccnc_display::highlight(data, ccnc.lat_hud, i.desire)?;
    }
    Ok(())
}

pub const TUNNEL_REFUSAL_FRAMES: u32 = 200;
pub const TUNNEL_REFUSAL_FIELD: &str = "ALERTS_4";
pub const TUNNEL_REFUSAL_VALUE: f64 = 215.;

/// Lane-change refusal text in a no-lane-change tunnel (`ALERTS_4 = 215`),
/// held for 2 s on checked CCNC clusters (`NON_DBC_CLUSTER_VALUE_CARS`).
#[derive(Debug, Default)]
pub struct TunnelRefusal {
    until: u32,
}

impl TunnelRefusal {
    pub fn apply(
        &mut self,
        data: &mut Values,
        hud: &HudInput,
        tunnel: bool,
    ) -> Result<(), Error> {
        if matches!(hud.desire, 3 | 4) {
            self.until = 0;
        } else if tunnel && hud.active && hud.blinker[0] != hud.blinker[1] {
            self.until = hud.frame.saturating_add(TUNNEL_REFUSAL_FRAMES);
        }
        if hud.ccnc.non_dbc_car
            && hud.frame < self.until
            && super::wire::get(data, TUNNEL_REFUSAL_FIELD)? == 0.
        {
            data.insert(TUNNEL_REFUSAL_FIELD.into(), TUNNEL_REFUSAL_VALUE);
        }
        Ok(())
    }
}

pub fn background(
    enabled: bool,
    active: bool,
    paddle: bool,
    paddle_mode: i32,
    turning: bool,
) -> f64 {
    if (active && turning) || (paddle_mode > 0 && paddle) {
        6.
    } else if enabled {
        1.
    } else if active {
        3.
    } else {
        7.
    }
}

#[cfg(test)]
mod recognition_tests {
    use super::*;
    use openpilot_ssikssik::lane_input::Paint;
    const WHITE: Paint = Paint {
        kind: Some("dashed"),
        color: Some("white"),
        reset_ns: None,
    };
    const YELLOW: Paint = Paint {
        kind: None,
        color: Some("yellow"),
        reset_ns: None,
    };
    const EMPTY: Paint = Paint {
        kind: None,
        color: None,
        reset_ns: None,
    };

    fn fields(display: &mut CcncDisplay, input: &HudInput) -> Values {
        let mut data = Values::default();
        data.insert("TARGET_DISTANCE".into(), 204.6);
        data.insert("LANE_HIGHLIGHT".into(), 0.);
        for n in 1..=6 {
            data.insert(format!("ALERTS_{n}").into(), 0.);
            data.insert(format!("SOUNDS_{n}").into(), 0.);
        }
        hud(&mut data, input, display).unwrap();
        data
    }

    fn lanes(display: &mut CcncDisplay, input: &HudInput) -> [f64; 2] {
        let data = fields(display, input);
        [data["LANELINE_LEFT"], data["LANELINE_RIGHT"]]
    }

    #[test]
    fn ev4_encodes_the_requested_gap_and_lanes_without_enabling_extra_alerts() {
        let mut display = CcncDisplay::default();
        let mut input = HudInput {
            ev4: true,
            lead_visible: true,
            lead_distance: 12.,
            lane_lines: [10, 11],
            lane_visible: [true; 2],
            lane_check: 1,
            ..Default::default()
        };
        input.ccnc.non_dbc_car = true;
        input.ccnc.desired_distance = 32.;
        input.ccnc.lat_hud = 1;
        let off = fields(&mut display, &input);
        assert_eq!((off["TARGET"], off["DISTANCE_LEAD"]), (3., 1.));
        assert_eq!(off["TARGET_DISTANCE"], 204.6);
        input.enabled = true;
        let on = fields(&mut display, &input);
        assert_eq!((on["TARGET"], on["TARGET_DISTANCE"]), (1., 32.));
        assert_eq!((on["LANELINE_LEFT"], on["LANELINE_RIGHT"]), (8., 4.));
        assert_eq!(on["LANE_HIGHLIGHT"], 1.);
        assert_eq!((on["ALERTS_5"], on["SOUNDS_4"]), (0., 0.));
        input.ccnc.desired_distance = 0.;
        input.lane_visible[0] = false;
        let missing = fields(&mut display, &input);
        assert_eq!(missing["TARGET_DISTANCE"], 204.6);
        assert_eq!(
            (missing["LANELINE_LEFT"], missing["LANE_HIGHLIGHT"]),
            (14., 0.)
        );
        input.ev4 = false;
        let other = fields(&mut display, &input);
        assert_eq!(
            (other["TARGET_DISTANCE"], other["LANELINE_LEFT"]),
            (12., 0.)
        );
    }

    #[test]
    fn ev4_traffic_state_precedes_roundabout_until_green_expires() {
        let mut display = CcncDisplay::default();
        let mut input = HudInput {
            ev4: true,
            roundabout: true,
            ..Default::default()
        };
        for (frame, traffic, expected) in [
            (0, 0, 6.),
            (5, 1, 5.),
            (10, 2, 8.),
            (205, 2, 8.),
            (210, 2, 6.),
        ] {
            input.frame = frame;
            input.ccnc.traffic_state = traffic;
            assert_eq!(fields(&mut display, &input)["BACKGROUND"], expected);
        }
    }

    #[test]
    fn ccnc_paint_preserves_warnings_camera_and_trailer() {
        let mut display = CcncDisplay::default();
        let mut input = HudInput {
            lane_visible: [true; 2],
            change_available: [false, true],
            ..Default::default()
        };
        assert_eq!(lanes(&mut display, &input), [2., 6.]);
        input.ccnc.markings = Some([EMPTY; 2]);
        assert_eq!(lanes(&mut display, &input), [14., 14.]);
        input.ccnc.markings = Some([WHITE; 2]);
        assert_eq!(lanes(&mut display, &input), [8., 10.]);
        input.ccnc.markings = Some([WHITE, YELLOW]);
        input.blindspot[0] = true;
        assert_eq!(lanes(&mut display, &input), [4., 4.]);
        input.blindspot[0] = false;
        input.lane_lines = [20, 10];
        assert_eq!(lanes(&mut display, &input), [4., 6.]);
        // The option must not enable camera dash codes on a side with stock data.
        input.ccnc.non_dbc_car = true;
        input.lane_lines = [10, 0];
        assert_eq!(lanes(&mut display, &input), [2., 4.]);
        input.lane_lines = [0, 0];
        input.frame = 50;
        input.lane_depart[0] = true;
        input.stock_lane_lines = Some([None, Some(4.)]);
        assert_eq!(lanes(&mut display, &input), [1., 4.]);
        input.trailer = true;
        assert_eq!(lanes(&mut display, &input), [2., 2.]);
    }

    #[test]
    fn ccnc_separate_expiry_slow_hold_and_generation_reset() {
        let mut display = CcncDisplay::default();
        let mut input = HudInput {
            lane_visible: [true; 2],
            ..Default::default()
        };
        let mut show = |frame, left, right, slow, changing| {
            input.frame = frame;
            input.ccnc.markings = Some([left, right]);
            input.ccnc.slow = slow;
            input.ccnc.lane_change_active = changing;
            lanes(&mut display, &input)
        };
        assert_eq!(show(0, WHITE, YELLOW, false, false), [8., 4.]);
        assert_eq!(show(500, EMPTY, EMPTY, false, false), [8., 4.]);
        assert_eq!(
            show(
                501,
                Paint {
                    kind: None,
                    ..WHITE
                },
                EMPTY,
                false,
                false
            ),
            [0., 0.]
        );
        assert_eq!(show(502, EMPTY, EMPTY, true, false), [0., 0.]);
        assert_eq!(show(503, EMPTY, EMPTY, false, true), [8., 4.]);
        assert_eq!(show(1100, EMPTY, EMPTY, true, false), [8., 4.]);
        let reset = Paint {
            reset_ns: Some(1),
            ..EMPTY
        };
        assert_eq!(show(1101, reset, EMPTY, false, false), [14., 4.]);
        assert_eq!(show(1102, WHITE, EMPTY, false, false), [8., 4.]);
        assert_eq!(show(1103, reset, EMPTY, false, false), [8., 4.]);
    }

    #[test]
    fn tunnel_refusal_sets_alerts4_for_two_seconds_on_non_dbc_cars_only() {
        let mut refusal = TunnelRefusal::default();
        let mut input = HudInput {
            frame: 10,
            active: true,
            blinker: [true, false],
            ..Default::default()
        };
        input.ccnc.non_dbc_car = true;
        let mut data = Values::from([("ALERTS_4".into(), 0.)]);
        refusal.apply(&mut data, &input, true).unwrap();
        assert_eq!(data["ALERTS_4"], TUNNEL_REFUSAL_VALUE);

        // Holds for 200 frames even after blinker releases.
        input.blinker = [false, false];
        input.frame = 209;
        let mut held = Values::from([("ALERTS_4".into(), 0.)]);
        refusal.apply(&mut held, &input, false).unwrap();
        assert_eq!(held["ALERTS_4"], TUNNEL_REFUSAL_VALUE);

        // Expires at frame 210.
        input.frame = 210;
        let mut expired = Values::from([("ALERTS_4".into(), 0.)]);
        refusal.apply(&mut expired, &input, false).unwrap();
        assert_eq!(expired["ALERTS_4"], 0.);

        // Active lane-change desire (3/4) clears refusal immediately.
        input.frame = 300;
        input.blinker = [false, true];
        let mut set_again = Values::from([("ALERTS_4".into(), 0.)]);
        refusal.apply(&mut set_again, &input, true).unwrap();
        assert_eq!(set_again["ALERTS_4"], TUNNEL_REFUSAL_VALUE);
        input.frame = 305;
        input.desire = 4;
        let mut cleared = Values::from([("ALERTS_4".into(), 0.)]);
        refusal.apply(&mut cleared, &input, true).unwrap();
        assert_eq!(cleared["ALERTS_4"], 0.);

        // Existing ALERTS_4 text is never overwritten, and non-checked clusters stay 0.
        input.desire = 0;
        input.frame = 400;
        let mut busy = Values::from([("ALERTS_4".into(), 83.)]);
        refusal.apply(&mut busy, &input, true).unwrap();
        assert_eq!(busy["ALERTS_4"], 83.);

        input.ccnc.non_dbc_car = false;
        let mut other = Values::from([("ALERTS_4".into(), 0.)]);
        refusal.apply(&mut other, &input, true).unwrap();
        assert_eq!(other["ALERTS_4"], 0.);

        // Hazards (both blinkers) do not trigger tunnel refusal.
        let mut hazard_refusal = TunnelRefusal::default();
        input.ccnc.non_dbc_car = true;
        input.blinker = [true, true];
        let mut haz = Values::from([("ALERTS_4".into(), 0.)]);
        hazard_refusal.apply(&mut haz, &input, true).unwrap();
        assert_eq!(haz["ALERTS_4"], 0.);
    }
}
