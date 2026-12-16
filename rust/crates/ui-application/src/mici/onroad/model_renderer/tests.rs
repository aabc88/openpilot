//! Unit tests for C4 (`mici`) model renderer alignment, `NewUiLeadInfo`,
//! `LeadBar`, and Traverse radar display alignment, using a recording [`Draw`].
use super::{
    drawing::{draw_lane_lines, draw_path_polygon, lateral_only_path, PathDraw, LATERAL_ONLY_COLORS},
    geometry::{update_geometry, GeometryState},
    gradient::build_experimental_gradient,
    lead_bar::{
        decode_car_fingerprint, project_lead_target, read_lead_info_param, render_lead_bar,
        topic_fresh, AlignmentCache, LeadBar, LeadBarFrame, LeadBarTarget, LeadSample,
        ProjectionInputs, RadarDisplayAlignment, TRAVERSE_FINGERPRINT,
    },
    lead_info::{
        lead_info_color, lead_info_text, lead_speed_text, LeadInfo, RelSpeedFilter, INFO_AMBER,
        INFO_GREEN, INFO_NEUTRAL, INFO_RED,
    },
    Filters,
};
use crate::{
    display_clock::DisplayClock,
    onroad::model_renderer::{
        colors,
        common::ModelPoints,
        points::ModelPoint,
        projection::Projection,
    },
    paint::color,
    params::Read,
    state::Status,
    Error,
};
use capnp::{message::Builder, serialize};
use openpilot_cereal::{car_capnp::car_params, log_capnp::event};
use openpilot_messaging::state::{Options, State};
use openpilot_ui_framework::{
    draw::{Draw, PolygonPaint, TextDraw},
    geometry::{Point, Rect},
    polygon::Gradient,
    text::{Font, Measure},
    Error as UiError,
};

const VIEW: Rect = Rect {
    x: 0.,
    y: 0.,
    width: 536.,
    height: 240.,
};

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Rounded {
        rect: (f32, f32, f32, f32),
        roundness: f32,
        segments: i32,
        color: u32,
    },
    Text {
        text: String,
        position: (f32, f32),
        size: f32,
        color: u32,
        font: Font,
    },
    PolygonColor {
        points: Vec<(f32, f32)>,
        color: u32,
    },
    PolygonGradient {
        points: Vec<(f32, f32)>,
        start: (f32, f32),
        end: (f32, f32),
        colors: Vec<u32>,
        stops: Vec<f32>,
    },
}

#[derive(Default)]
struct Recorder {
    ops: Vec<Op>,
}

impl Recorder {
    fn rounded(&self) -> Vec<((f32, f32, f32, f32), f32, i32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Rounded {
                    rect,
                    roundness,
                    segments,
                    color,
                } => Some((*rect, *roundness, *segments, *color)),
                _ => None,
            })
            .collect()
    }

    fn texts(&self) -> Vec<(String, (f32, f32), f32, u32, Font)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Text {
                    text,
                    position,
                    size,
                    color,
                    font,
                } => Some((text.clone(), *position, *size, *color, *font)),
                _ => None,
            })
            .collect()
    }

    fn clear(&mut self) {
        self.ops.clear();
    }
}

/// Every character 0.5 of the font size wide, one font size high
/// (matches `openpilot/selfdrive/ui/mici/tests/test_lead_bar.py`).
impl Measure for Recorder {
    fn measure_default(&self, text: &str, size: i32) -> Result<i32, UiError> {
        let count = i32::try_from(text.chars().count()).unwrap_or(0);
        Ok(count * (size / 2))
    }

    fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
        Point {
            x: 0.5 * size * text.chars().count() as f32,
            y: size,
        }
    }
}

impl Draw for Recorder {
    fn text(&mut self, text: TextDraw<'_>) -> Result<(), UiError> {
        self.ops.push(Op::Text {
            text: text.text.into(),
            position: (text.position.x, text.position.y),
            size: text.size,
            color: text.color,
            font: text.font,
        });
        Ok(())
    }

    fn rounded(&mut self, rect: Rect, roundness: f32, color: u32) -> Result<(), UiError> {
        self.rounded_segments(rect, roundness, -1, color, false)
    }

    fn rounded_segments(
        &mut self,
        rect: Rect,
        roundness: f32,
        segments: i32,
        color: u32,
        border: bool,
    ) -> Result<(), UiError> {
        assert!(!border);
        self.ops.push(Op::Rounded {
            rect: (rect.x, rect.y, rect.width, rect.height),
            roundness,
            segments,
            color,
        });
        Ok(())
    }

    fn shaded_strip(&mut self, points: &[Point], paint: PolygonPaint<'_>) -> Result<(), UiError> {
        let pts = points.iter().map(|p| (p.x, p.y)).collect();
        match paint {
            PolygonPaint::Color(color) => self.ops.push(Op::PolygonColor { points: pts, color }),
            PolygonPaint::Gradient {
                start,
                end,
                colors,
                stops,
            } => self.ops.push(Op::PolygonGradient {
                points: pts,
                start: (start.x, start.y),
                end: (end.x, end.y),
                colors: colors.to_vec(),
                stops: stops.to_vec(),
            }),
        }
        Ok(())
    }

    fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), UiError> {
        unreachable!("no border calls expected")
    }

    fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), UiError> {
        unreachable!("no texture calls expected")
    }

    fn scissor(&mut self, _: Option<Rect>) -> Result<(), UiError> {
        unreachable!("no scissor calls expected")
    }
}

fn rgba(value: u32) -> (u8, u8, u8, u8) {
    let [r, g, b, a] = value.to_le_bytes();
    (r, g, b, a)
}

fn close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "{actual} != {expected} (tol {tol})"
    );
}

struct MockParams(Option<Vec<u8>>);

impl Read for MockParams {
    fn bytes(&self, _key: &str) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.0.clone())
    }
}

fn encode_car_params_raw(fingerprint: &str) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut cp = message.init_root::<car_params::Builder<'_>>();
    cp.set_car_fingerprint(fingerprint);
    serialize::write_message_to_words(&message)
}

fn event_car_params(fingerprint: &str) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut root = message.init_root::<event::Builder<'_>>();
    root.set_valid(true);
    let mut cp = root.init_car_params();
    cp.set_car_fingerprint(fingerprint);
    serialize::write_message_to_words(&message)
}

fn event_radar_state(valid: bool, lead: LeadSample) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut root = message.init_root::<event::Builder<'_>>();
    root.set_valid(valid);
    let mut one = root.init_radar_state().init_lead_one();
    one.set_status(lead.status);
    one.set_d_rel(lead.d_rel as f32);
    one.set_y_rel(lead.y_rel as f32);
    one.set_v_rel(lead.v_rel as f32);
    one.set_radar(lead.radar);
    one.set_radar_track_id(lead.track_id);
    serialize::write_message_to_words(&message)
}

fn event_model_v2(valid: bool) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut root = message.init_root::<event::Builder<'_>>();
    root.set_valid(valid);
    let _ = root.init_model_v2();
    serialize::write_message_to_words(&message)
}

fn event_live_calibration(valid: bool) -> Vec<u8> {
    let mut message = Builder::new_default();
    let mut root = message.init_root::<event::Builder<'_>>();
    root.set_valid(valid);
    let _ = root.init_live_calibration();
    serialize::write_message_to_words(&message)
}

fn test_projection() -> Projection {
    let mut projection = Projection {
        clip: Rect {
            x: -500.,
            y: -500.,
            width: 1536.,
            height: 1240.,
        },
        ..Default::default()
    };
    projection.set_transform([[268., -400., 0.], [100., 0., 400.], [1., 0., 0.]]);
    projection
}

#[test]
fn lead_info_color_matches_python_scale() {
    for (kph, expected) in [
        (0.0, INFO_NEUTRAL),
        (1.0, INFO_NEUTRAL),
        (-1.0, INFO_NEUTRAL),
        (20.0, INFO_GREEN),
        (40.0, INFO_GREEN),
        (-10.5, INFO_AMBER),
        (-20.0, INFO_RED),
        (-60.0, INFO_RED),
        (f64::NAN, INFO_NEUTRAL),
        (f64::INFINITY, INFO_NEUTRAL),
    ] {
        assert_eq!(lead_info_color(kph), expected, "kph={kph}");
    }

    let greens: Vec<i16> = [2.0, 6.0, 10.0, 15.0, 20.0]
        .into_iter()
        .map(|k| {
            let (r, g, _) = lead_info_color(k);
            i16::from(g) - i16::from(r)
        })
        .collect();
    let reds: Vec<i16> = [-2.0, -6.0, -10.0, -15.0, -20.0]
        .into_iter()
        .map(|k| {
            let (r, g, _) = lead_info_color(k);
            i16::from(r) - i16::from(g)
        })
        .collect();
    assert!(greens.windows(2).all(|w| w[0] <= w[1]) && greens[0] < greens[greens.len() - 1]);
    assert!(reds.windows(2).all(|w| w[0] <= w[1]) && reds[0] < reds[reds.len() - 1]);
}

#[test]
fn lead_info_text_and_speed_formatting_match_python() {
    for (d_rel, v_rel, metric, expected_speed, expected_dist) in [
        (35.4, 12.0 / 3.6, true, "+12 km/h", "35 m"),
        (8.44, -5.0 / 3.6, true, "-5 km/h", "8.4 m"),
        (20.0, 0.1, true, "0 km/h", "20 m"),
        (20.0, -0.1, true, "0 km/h", "20 m"),
        (30.0, 10.0 / 2.2369363, false, "+10 mph", "98 ft"),
        (9.94, 0.0, true, "0 km/h", "9.9 m"),
        (10.0, 0.0, true, "0 km/h", "10 m"),
    ] {
        let info = LeadInfo::new(d_rel, v_rel, metric);
        let (speed, dist) = lead_info_text(info, v_rel);
        assert_eq!((speed.as_str(), dist.as_str()), (expected_speed, expected_dist));
    }
    // Python round(): ties to even.
    assert_eq!(lead_speed_text(2.5 / 3.6, true), "+2 km/h");
    assert_eq!(lead_speed_text(1.5 / 3.6, true), "+2 km/h");
    assert_eq!(lead_speed_text(0.5 / 3.6, true), "0 km/h");
}

#[test]
fn rel_speed_filter_smooths_and_restarts_on_track_gap_or_nan() {
    let mut filter = RelSpeedFilter::new();
    assert_eq!(filter.update(0.0, 2, 0.0), Some(0.0));
    let smoothed = filter.update(5.0, 2, 0.05).unwrap();
    assert!(smoothed > 0.0 && smoothed < 5.0 * 0.3);
    // Different radar track restarts immediately.
    assert_eq!(filter.update(5.0, 3, 0.10), Some(5.0));
    // Gap longer than 0.5 s restarts immediately.
    assert_eq!(filter.update(-4.0, 3, 0.70), Some(-4.0));
    // Negative track IDs do not count as a track replacement.
    let kept = filter.update(0.0, -1, 0.75).unwrap();
    assert!(kept > -4.0 && kept < 0.0);
    // Non-finite input resets the filter.
    assert_eq!(filter.update(f64::NAN, 3, 0.80), None);
    assert_eq!(filter.value, None);
}

#[test]
fn lead_bar_colors_geometry_and_bounded_width() {
    for (radar, rgb) in [(true, LeadBar::RADAR_COLOR), (false, LeadBar::VISION_COLOR)] {
        for (width, expected_width) in [(2.0, 24.0), (64.0, 64.0), (400.0, 140.0)] {
            let mut bar = LeadBar::new();
            let mut draw = Recorder::default();
            let target = LeadBarTarget::new(268.0, 140.0, width, radar);
            bar.draw(&mut draw, Some(target), 0.0).unwrap();
            assert!(draw.ops.is_empty());
            bar.draw(&mut draw, Some(target), 0.18).unwrap();
            let w = expected_width as f32;
            assert_eq!(
                draw.rounded(),
                vec![
                    ((267.0 - w / 2.0, 139.0, w + 2.0, 5.0), 1.0, 6, color(0, 0, 0, 160)),
                    (
                        (268.0 - w / 2.0, 140.0, w, 3.0),
                        1.0,
                        6,
                        color(rgb.0, rgb.1, rgb.2, 255),
                    ),
                ]
            );
        }
    }
}

#[test]
fn lead_bar_fade_uses_elapsed_time_not_frame_count() {
    for fps in [20, 30, 60] {
        let mut bar = LeadBar::new();
        let mut draw = Recorder::default();
        let target = LeadBarTarget::new(268.0, 140.0, 64.0, true);
        for frame in 0..=fps {
            let t = f64::from(frame) / f64::from(fps);
            bar.draw(&mut draw, Some(target), t).unwrap();
            close(bar.alpha, (t / 0.18).min(1.0), 1e-6);
        }
        for frame in 1..=fps {
            let dt = f64::from(frame) / f64::from(fps);
            bar.draw(&mut draw, None, 1.0 + dt).unwrap();
            close(bar.alpha, (1.0 - dt / 0.20).max(0.0), 1e-6);
        }
        assert!(bar.target().is_none() && bar.geometry().is_none());
        let count = draw.ops.len();
        bar.draw(&mut draw, None, 2.05).unwrap();
        assert_eq!(draw.ops.len(), count);
    }
}

#[test]
fn lead_bar_dropout_reappearance_and_source_color_change() {
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let radar = LeadBarTarget {
        track_id: 2,
        ..LeadBarTarget::new(200.0, 120.0, 60.0, true)
    };
    let vision = LeadBarTarget::new(200.0, 120.0, 60.0, false);

    bar.draw(&mut draw, Some(radar), 0.0).unwrap();
    bar.draw(&mut draw, Some(radar), 0.18).unwrap();
    bar.draw(&mut draw, None, 0.28).unwrap();
    close(bar.alpha, 0.5, 1e-6);

    bar.draw(&mut draw, Some(vision), 0.37).unwrap();
    close(bar.alpha, 1.0, 1e-6);
    let last_bar = draw.rounded().last().unwrap().3;
    assert_eq!(
        rgba(last_bar),
        (
            LeadBar::VISION_COLOR.0,
            LeadBar::VISION_COLOR.1,
            LeadBar::VISION_COLOR.2,
            255
        )
    );

    bar.draw(&mut draw, None, 0.47).unwrap();
    let faded = rgba(draw.rounded().last().unwrap().3);
    assert_eq!(
        (faded.0, faded.1, faded.2),
        LeadBar::VISION_COLOR
    );
    assert!((f64::from(faded.3) - 127.5).abs() <= 0.5);

    bar.draw(&mut draw, None, 0.57).unwrap();
    assert_eq!(bar.alpha, 0.0);
    assert!(bar.target().is_none());
}

#[test]
fn lead_bar_new_radar_track_snaps_without_sliding() {
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let old = LeadBarTarget {
        track_id: 2,
        ..LeadBarTarget::new(160.0, 120.0, 60.0, true)
    };
    let new = LeadBarTarget {
        track_id: 3,
        ..LeadBarTarget::new(360.0, 160.0, 100.0, true)
    };
    bar.draw(&mut draw, Some(old), 0.0).unwrap();
    bar.draw(&mut draw, Some(old), 0.18).unwrap();
    bar.draw(&mut draw, Some(new), 0.23).unwrap();
    assert_eq!(bar.alpha, 0.0);
    assert_eq!(bar.geometry(), Some((360.0, 160.0, 100.0)));
    bar.draw(&mut draw, Some(new), 0.32).unwrap();
    close(bar.alpha, 0.5, 1e-6);
}

#[test]
fn lead_bar_same_target_position_is_smoothed_in_display_only() {
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let old = LeadBarTarget {
        track_id: 2,
        ..LeadBarTarget::new(160.0, 120.0, 60.0, true)
    };
    let new = LeadBarTarget {
        track_id: 2,
        ..LeadBarTarget::new(180.0, 130.0, 80.0, true)
    };
    bar.draw(&mut draw, Some(old), 0.0).unwrap();
    bar.draw(&mut draw, Some(old), 0.18).unwrap();
    bar.draw(&mut draw, Some(new), 0.23).unwrap();
    let (x, y, width) = bar.geometry().unwrap();
    assert!(x > 160.0 && x < 180.0);
    assert!(y > 120.0 && y < 130.0);
    assert!(width > 60.0 && width < 80.0);
    assert_eq!((new.x, new.y, new.width), (180.0, 130.0, 80.0));
}

#[test]
fn lead_bar_clock_discontinuity_and_invalid_geometry() {
    for now in [-1.0, 1.0, f64::NAN, f64::INFINITY] {
        let mut bar = LeadBar::new();
        let mut draw = Recorder::default();
        let target = LeadBarTarget::new(268.0, 140.0, 64.0, true);
        bar.draw(&mut draw, Some(target), 0.0).unwrap();
        bar.draw(&mut draw, Some(target), 0.18).unwrap();
        draw.clear();
        bar.draw(&mut draw, None, now).unwrap();
        assert_eq!(bar.alpha, 0.0);
        assert!(draw.ops.is_empty());
        assert!(bar.geometry().is_none());
    }

    for (x, y, width) in [
        (f64::NAN, 1.0, 60.0),
        (1.0, f64::INFINITY, 60.0),
        (1.0, 1.0, f64::NAN),
        (1.0, 1.0, 0.0),
        (1.0, 1.0, -2.0),
    ] {
        let mut bar = LeadBar::new();
        let mut draw = Recorder::default();
        let valid = LeadBarTarget::new(268.0, 140.0, 64.0, true);
        bar.draw(&mut draw, Some(valid), 0.0).unwrap();
        bar.draw(&mut draw, Some(valid), 0.18).unwrap();
        bar.draw(&mut draw, Some(LeadBarTarget::new(x, y, width, false)), 0.28)
            .unwrap();
        close(bar.alpha, 0.5, 1e-6);
        assert_eq!(bar.geometry(), Some((268.0, 140.0, 64.0)));
        bar.draw(&mut draw, None, 0.38).unwrap();
        assert_eq!(bar.alpha, 0.0);
    }
}

#[test]
fn lead_bar_info_label_placement_fading_clamping_flip_and_smoothing() {
    // Top-right placement and fade-out retaining last values.
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let target = LeadBarTarget {
        x: 268.0,
        y: 140.0,
        width: 64.0,
        radar: true,
        track_id: 2,
        info: Some(LeadInfo::new(35.0, -20.0 / 3.6, true)),
        bounds: Some((0.0, 0.0, 536.0, 240.0)),
    };
    bar.draw(&mut draw, Some(target), 0.0).unwrap();
    bar.draw(&mut draw, Some(target), 0.18).unwrap();
    let texts = draw.texts();
    assert_eq!(texts.len(), 2);
    assert_eq!(texts[0].0, "-20 km/h");
    assert_eq!(texts[1].0, "35 m");
    assert_eq!(texts[0].2, 17.0);
    assert_eq!(texts[1].2, 14.0);
    assert_eq!(rgba(texts[0].3), (255, 55, 55, 255));
    assert_eq!(rgba(texts[1].3), (235, 238, 240, 235));
    assert_eq!(texts[0].4, Font::Bold);
    assert_eq!(texts[1].4, Font::Bold);
    let car_width = 64.0 / 0.8;
    assert!(f64::from(texts[0].1 .0) > 268.0 + car_width / 2.0);
    assert!(f64::from(texts[0].1 .1) < 140.0 - car_width * 0.3);

    draw.clear();
    bar.draw(&mut draw, None, 0.28).unwrap();
    let faded = draw.texts();
    assert_eq!(faded[0].0, "-20 km/h");
    assert!((f64::from(rgba(faded[0].3).3) - 127.5).abs() <= 0.5);

    // Clamps inside screen bounds.
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let corner = LeadBarTarget {
        x: 520.0,
        y: 30.0,
        width: 120.0,
        radar: true,
        track_id: 2,
        info: Some(LeadInfo::new(5.0, 1.0, true)),
        bounds: Some((0.0, 0.0, 536.0, 240.0)),
    };
    bar.draw(&mut draw, Some(corner), 0.0).unwrap();
    bar.draw(&mut draw, Some(corner), 0.18).unwrap();
    let (bx, by, bw, bh) = draw.rounded().last().unwrap().0;
    assert!(bx >= 0.0 && bx + bw <= 536.0 && by >= 0.0 && by + bh <= 240.0);

    // Moves to top-left at the right edge instead of covering the car.
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let right_edge = LeadBarTarget {
        x: 500.0,
        y: 130.0,
        width: 56.0,
        radar: true,
        track_id: 2,
        info: Some(LeadInfo::new(14.0, -1.0, true)),
        bounds: Some((0.0, 0.0, 536.0, 240.0)),
    };
    bar.draw(&mut draw, Some(right_edge), 0.0).unwrap();
    bar.draw(&mut draw, Some(right_edge), 0.18).unwrap();
    let (bx, _, bw, _) = draw.rounded().last().unwrap().0;
    assert!(f64::from(bx + bw) <= 500.0 - (56.0 / 0.8) / 2.0);

    // Smooths v_rel_shown and resets for a new track ID.
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let first = LeadBarTarget {
        x: 268.0,
        y: 140.0,
        width: 64.0,
        radar: true,
        track_id: 2,
        info: Some(LeadInfo::new(30.0, 0.0, true)),
        bounds: None,
    };
    bar.draw(&mut draw, Some(first), 0.0).unwrap();
    bar.draw(&mut draw, Some(first), 0.05).unwrap();
    let jump = LeadBarTarget {
        info: Some(LeadInfo::new(30.0, 20.0 / 3.6, true)),
        ..first
    };
    bar.draw(&mut draw, Some(jump), 0.10).unwrap();
    let shown = bar.v_rel_shown().unwrap();
    assert!(shown > 0.0 && shown < (20.0 / 3.6) * 0.3);
    let other = LeadBarTarget {
        x: 300.0,
        y: 150.0,
        track_id: 3,
        info: Some(LeadInfo::new(25.0, 20.0 / 3.6, true)),
        ..first
    };
    bar.draw(&mut draw, Some(other), 0.15).unwrap();
    bar.draw(&mut draw, Some(other), 0.20).unwrap();
    close(bar.v_rel_shown().unwrap(), 20.0 / 3.6, 1e-6);

    // No info draws the bar only.
    let mut bar = LeadBar::new();
    let mut draw = Recorder::default();
    let no_info = LeadBarTarget {
        track_id: 2,
        ..LeadBarTarget::new(268.0, 140.0, 64.0, true)
    };
    bar.draw(&mut draw, Some(no_info), 0.0).unwrap();
    bar.draw(&mut draw, Some(no_info), 0.18).unwrap();
    assert_eq!(draw.rounded().len(), 2);
    assert!(draw.texts().is_empty());
}

#[test]
fn traverse_radar_display_alignment_and_cache() {
    let alignment = RadarDisplayAlignment::for_fingerprint(TRAVERSE_FINGERPRINT).unwrap();
    assert!(RadarDisplayAlignment::for_fingerprint("CHEVROLET_TRAILBLAZER").is_none());
    close(alignment.shift(-5.0), 0.29, 1e-12);
    close(alignment.shift(20.0), 0.29 + 0.0064 * 20.0, 1e-12);
    close(alignment.shift(120.0), 0.29 + 0.0064 * 80.0, 1e-12);
    close(alignment.left(20.0, 0.0), 0.29 + 0.0064 * 20.0, 1e-12);
    close(alignment.right(20.0, 1.0), 1.0 - (0.29 + 0.0064 * 20.0), 1e-12);
    assert_eq!(alignment.left(f64::NAN, 1.5), 1.5);
    assert!(alignment.left(20.0, f64::NAN).is_nan());

    let raw = encode_car_params_raw(TRAVERSE_FINGERPRINT);
    assert_eq!(
        decode_car_fingerprint(&raw).as_deref(),
        Some(TRAVERSE_FINGERPRINT)
    );
    assert_eq!(decode_car_fingerprint(&[]), None);

    // Fallback to CarParamsPersistent when live carParams has not arrived yet.
    let mut sm = State::new(&["carParams"], Options::default()).unwrap();
    let persistent = MockParams(Some(raw));
    let mut cache = AlignmentCache::new(&persistent, 0.0);
    assert_eq!(cache.resolve(&sm, &persistent, 1.0), Some(alignment));

    // Live carParams overrides persistent and follows changes.
    sm.update(2.0, &[event_car_params("CHEVROLET_TRAILBLAZER")])
        .unwrap();
    assert_eq!(cache.resolve(&sm, &persistent, 2.0), None);
    sm.update(3.0, &[event_car_params(TRAVERSE_FINGERPRINT)])
        .unwrap();
    assert_eq!(cache.resolve(&sm, &persistent, 3.0), Some(alignment));
}

#[test]
fn project_lead_target_anchors_to_vehicle_base_and_gates_bounds() {
    let path = [
        ModelPoint([0., 0., 0.]),
        ModelPoint([20., 0., 0.]),
        ModelPoint([50., 0., 0.]),
    ];
    let projection = test_projection();

    for (distance, lateral) in [
        (10.0, 0.0),
        (20.0, -1.0),
        (20.0, 1.0),
        (50.0, 0.0),
        (90.0, 0.0),
    ] {
        let target = project_lead_target(
            LeadSample {
                status: true,
                d_rel: distance,
                y_rel: lateral,
                v_rel: -3.0,
                radar: true,
                track_id: 2,
            },
            &ProjectionInputs {
                path: &path,
                path_height: 1.22,
                projection: &projection,
                rect: VIEW,
                alignment: None,
                metric: true,
                lead_info: true,
            },
        )
        .unwrap();
        close(target.x, 268.0 + 400.0 * lateral / distance, 1e-4);
        close(target.y, 100.0 + 400.0 * 1.22 / distance, 1e-4);
        close(target.width, 400.0 * 2.4 / distance * 0.8, 1e-4);
        assert_eq!(target.info, Some(LeadInfo::new(distance, -3.0, true)));
        assert_eq!(target.bounds, Some((0.0, 0.0, 536.0, 240.0)));
    }

    // Traverse alignment shifts only radar leads, leaving vision leads untouched.
    let traverse = RadarDisplayAlignment::for_fingerprint(TRAVERSE_FINGERPRINT);
    let radar_shifted = project_lead_target(
        LeadSample {
            status: true,
            d_rel: 20.0,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: true,
            track_id: 2,
        },
        &ProjectionInputs {
            path: &path,
            path_height: 1.22,
            projection: &projection,
            rect: VIEW,
            alignment: traverse,
            metric: true,
            lead_info: false,
        },
    )
    .unwrap();
    let shift = 0.29 + 0.0064 * 20.0;
    close(radar_shifted.x, 268.0 + 400.0 * shift / 20.0, 1e-4);
    assert!(radar_shifted.info.is_none());

    let vision_unshifted = project_lead_target(
        LeadSample {
            status: true,
            d_rel: 20.0,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: false,
            track_id: 0,
        },
        &ProjectionInputs {
            path: &path,
            path_height: 1.22,
            projection: &projection,
            rect: VIEW,
            alignment: traverse,
            metric: true,
            lead_info: false,
        },
    )
    .unwrap();
    close(vision_unshifted.x, 268.0, 1e-4);

    // Invalid lead values or offscreen projection return None (never clamped).
    for sample in [
        LeadSample {
            status: false,
            d_rel: 20.0,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: true,
            track_id: 1,
        },
        LeadSample {
            status: true,
            d_rel: 0.0,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: true,
            track_id: 1,
        },
        LeadSample {
            status: true,
            d_rel: -1.0,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: true,
            track_id: 1,
        },
        LeadSample {
            status: true,
            d_rel: f64::NAN,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: true,
            track_id: 1,
        },
        LeadSample {
            status: true,
            d_rel: 20.0,
            y_rel: f64::NAN,
            v_rel: 0.0,
            radar: true,
            track_id: 1,
        },
        // Very close lead projects below y = 240 - LeadBar::HEIGHT (100 + 400*1.22/3.5 = 239.4 > 237).
        LeadSample {
            status: true,
            d_rel: 3.5,
            y_rel: 0.0,
            v_rel: 0.0,
            radar: true,
            track_id: 1,
        },
    ] {
        assert!(project_lead_target(
            sample,
            &ProjectionInputs {
                path: &path,
                path_height: 1.22,
                projection: &projection,
                rect: VIEW,
                alignment: None,
                metric: true,
                lead_info: false,
            }
        )
        .is_none());
    }
}

#[test]
fn render_lead_bar_enforces_freshness_and_context_resets() {
    let mut sm = State::new(
        &["radarState", "modelV2", "liveCalibration"],
        Options::default(),
    )
    .unwrap();
    let sample = LeadSample {
        status: true,
        d_rel: 20.0,
        y_rel: 0.0,
        v_rel: -2.0,
        radar: true,
        track_id: 2,
    };
    // Frame 0 is rejected because topic_fresh requires receive_frame > 0.
    sm.update(
        10.0,
        &[
            event_radar_state(true, sample),
            event_model_v2(true),
            event_live_calibration(true),
        ],
    )
    .unwrap();
    assert!(!topic_fresh(&sm, "radarState", 0, 10.05, Some(0.35)));

    // Frame 1 passes freshness within [0, 0.35] and rejects stale/future/NaN.
    sm.update(
        100.0,
        &[
            event_radar_state(true, sample),
            event_model_v2(true),
            event_live_calibration(true),
        ],
    )
    .unwrap();
    assert!(topic_fresh(&sm, "radarState", 1, 100.05, Some(0.35)));
    assert!(!topic_fresh(&sm, "radarState", 1, 100.36, Some(0.35)));
    assert!(!topic_fresh(&sm, "radarState", 1, 99.99, Some(0.35)));
    assert!(!topic_fresh(&sm, "radarState", 1, f64::NAN, Some(0.35)));
    assert!(!topic_fresh(&sm, "radarState", 2, 100.05, Some(0.35)));
    // liveCalibration has no max_age limit.
    assert!(topic_fresh(&sm, "liveCalibration", 1, 500.0, None));

    let path = [
        ModelPoint([0., 0., 0.]),
        ModelPoint([20., 0., 0.]),
        ModelPoint([50., 0., 0.]),
    ];
    let projection = test_projection();
    let mut bar = LeadBar::new();
    let mut context = None;
    let mut draw = Recorder::default();

    let make_frame = |now: f64, started: bool, started_frame: i64, longitudinal: bool, rect: Rect| {
        LeadBarFrame {
            started,
            started_frame,
            longitudinal,
            model_frame: 1,
            clip_ready: true,
            path: &path,
            path_height: 1.22,
            projection: &projection,
            rect,
            metric: true,
            lead_info: true,
            alignment: None,
            now,
        }
    };

    // Fade in over 0.18 s.
    render_lead_bar(&mut bar, &mut context, &sm, &make_frame(100.0, true, 1, true, VIEW), &mut draw)
        .unwrap();
    render_lead_bar(&mut bar, &mut context, &sm, &make_frame(100.18, true, 1, true, VIEW), &mut draw)
        .unwrap();
    close(bar.alpha, 1.0, 1e-6);
    assert!(!draw.ops.is_empty());

    // Offroad resets and draws nothing.
    draw.clear();
    render_lead_bar(&mut bar, &mut context, &sm, &make_frame(100.20, false, 1, true, VIEW), &mut draw)
        .unwrap();
    assert_eq!(bar.alpha, 0.0);
    assert!(draw.ops.is_empty());

    // Re-establish full visibility, then test viewport change reset.
    sm.update(
        100.20,
        &[
            event_radar_state(true, sample),
            event_model_v2(true),
            event_live_calibration(true),
        ],
    )
    .unwrap();
    render_lead_bar(&mut bar, &mut context, &sm, &make_frame(100.20, true, 1, true, VIEW), &mut draw)
        .unwrap();
    render_lead_bar(&mut bar, &mut context, &sm, &make_frame(100.38, true, 1, true, VIEW), &mut draw)
        .unwrap();
    close(bar.alpha, 1.0, 1e-6);
    let narrower = Rect {
        width: 476.,
        ..VIEW
    };
    sm.update(
        100.40,
        &[
            event_radar_state(true, sample),
            event_model_v2(true),
            event_live_calibration(true),
        ],
    )
    .unwrap();
    render_lead_bar(
        &mut bar,
        &mut context,
        &sm,
        &make_frame(100.40, true, 1, true, narrower),
        &mut draw,
    )
    .unwrap();
    assert_eq!(bar.alpha, 0.0);

    // No longitudinal control resets and draws nothing.
    render_lead_bar(
        &mut bar,
        &mut context,
        &sm,
        &make_frame(100.58, true, 1, true, narrower),
        &mut draw,
    )
    .unwrap();
    close(bar.alpha, 1.0, 1e-6);
    draw.clear();
    render_lead_bar(
        &mut bar,
        &mut context,
        &sm,
        &make_frame(100.60, true, 1, false, narrower),
        &mut draw,
    )
    .unwrap();
    assert_eq!(bar.alpha, 0.0);
    assert!(draw.ops.is_empty());

    // New session (started_frame ahead of received frames) resets and stays hidden.
    sm.update(
        100.60,
        &[
            event_radar_state(true, sample),
            event_model_v2(true),
            event_live_calibration(true),
        ],
    )
    .unwrap();
    render_lead_bar(
        &mut bar,
        &mut context,
        &sm,
        &make_frame(100.60, true, 1, true, narrower),
        &mut draw,
    )
    .unwrap();
    render_lead_bar(
        &mut bar,
        &mut context,
        &sm,
        &make_frame(100.78, true, 1, true, narrower),
        &mut draw,
    )
    .unwrap();
    close(bar.alpha, 1.0, 1e-6);
    draw.clear();
    render_lead_bar(
        &mut bar,
        &mut context,
        &sm,
        &make_frame(100.80, true, 30, true, narrower),
        &mut draw,
    )
    .unwrap();
    assert_eq!(bar.alpha, 0.0);
    assert!(draw.ops.is_empty());
}

#[test]
fn read_lead_info_param_defaults_true_and_respects_stored_flag() {
    assert!(read_lead_info_param(&MockParams(None)).unwrap());
    assert!(read_lead_info_param(&MockParams(Some(b"1".to_vec()))).unwrap());
    assert!(!read_lead_info_param(&MockParams(Some(b"0".to_vec()))).unwrap());
}

#[test]
fn lane_lines_and_road_edges_are_white_and_continuous() {
    let quad = |v: f32| {
        vec![
            Point { x: v, y: v },
            Point { x: v + 1., y: v },
            Point { x: v + 1., y: v + 1. },
            Point { x: v, y: v + 1. },
        ]
    };
    let lanes = std::array::from_fn(|i| ModelPoints {
        raw: Vec::new(),
        projected: quad(i as f32),
    });
    let roads = std::array::from_fn(|i| ModelPoints {
        raw: Vec::new(),
        projected: quad((i + 4) as f32),
    });
    let deviations = [0.2_f32, 0.8_f32];

    let mut alphas = Vec::new();
    for prob in [0.0_f32, 0.1, 0.299, 0.301, 0.5, 0.7, 0.9] {
        let mut draw = Recorder::default();
        draw_lane_lines(&lanes, &roads, &[prob; 4], &deviations, VIEW, &mut draw).unwrap();
        assert_eq!(draw.ops.len(), 6);
        let expected_lane_alpha = ((f64::from(prob).clamp(0.0, 0.7)) * 255.0).trunc() as u8;
        for (i, op) in draw.ops.iter().enumerate() {
            let Op::PolygonColor { points, color: c } = op else {
                panic!("expected solid white polygon");
            };
            assert_eq!(points.len(), 4);
            let (r, g, b, a) = rgba(*c);
            assert_eq!((r, g, b), (255, 255, 255));
            if i < 4 {
                assert_eq!(a, expected_lane_alpha);
            }
        }
        let Op::PolygonColor { color: r0, .. } = &draw.ops[4] else {
            unreachable!()
        };
        let Op::PolygonColor { color: r1, .. } = &draw.ops[5] else {
            unreachable!()
        };
        assert_eq!(rgba(*r0).3, 178);
        assert_eq!(rgba(*r1).3, 50);
        alphas.push(expected_lane_alpha);
    }
    assert!(alphas.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(alphas[0], 0);
    assert_eq!(*alphas.last().unwrap(), 178);

    // Empty geometry draws nothing.
    let empty_lanes: [ModelPoints; 4] = Default::default();
    let empty_roads: [ModelPoints; 2] = Default::default();
    let mut draw = Recorder::default();
    draw_lane_lines(
        &empty_lanes,
        &empty_roads,
        &[0.9; 4],
        &[0.1; 2],
        VIEW,
        &mut draw,
    )
    .unwrap();
    assert!(draw.ops.is_empty());
}

#[test]
fn lateral_only_and_path_drawing_modes() {
    for status in [Status::Disengaged, Status::Engaged, Status::Override] {
        for lat_active in [false, true] {
            assert_eq!(
                lateral_only_path(status, lat_active),
                status == Status::Disengaged && lat_active
            );
        }
    }

    let path_pts = vec![
        Point { x: 200., y: 230. },
        Point { x: 220., y: 180. },
        Point { x: 240., y: 120. },
        Point { x: 296., y: 120. },
        Point { x: 316., y: 180. },
        Point { x: 336., y: 230. },
    ];
    let clock = DisplayClock::default();
    let empty_grad = Gradient::new((0., 1.), (0., 0.), Vec::new(), Vec::new());

    // Disengaged + lat_active draws grey LATERAL_ONLY_COLORS gradient in both normal & experimental modes.
    for experimental in [false, true] {
        let mut filters = Filters::default();
        let mut draw = Recorder::default();
        draw_path_polygon(
            PathDraw {
                projected: &path_pts,
                rect: VIEW,
                longitudinal: true,
                experimental,
                allow_throttle: true,
                status: Status::Disengaged,
                lat_active: true,
                clock: &clock,
                filters: &mut filters,
                gradient: &empty_grad,
            },
            &mut draw,
        )
        .unwrap();
        assert_eq!(draw.ops.len(), 1);
        let Op::PolygonGradient {
            points,
            start,
            end,
            colors: grad_colors,
            stops,
        } = &draw.ops[0]
        else {
            panic!("expected grey gradient for lateral-only path");
        };
        assert_eq!(points.len(), 6);
        assert_eq!(*start, (0., 240.));
        assert_eq!(*end, (0., 0.));
        assert_eq!(stops.as_slice(), &[0., 0.5, 1.]);
        assert_eq!(grad_colors.as_slice(), &LATERAL_ONLY_COLORS);
        assert!(grad_colors.iter().all(|c| {
            let (r, g, b, _) = rgba(*c);
            r == g && g == b
        }));
    }

    // Engaged / Override uses throttle gradient (not LATERAL_ONLY_COLORS).
    for status in [Status::Engaged, Status::Override] {
        let mut filters = Filters::default();
        let mut draw = Recorder::default();
        draw_path_polygon(
            PathDraw {
                projected: &path_pts,
                rect: VIEW,
                longitudinal: true,
                experimental: false,
                allow_throttle: true,
                status,
                lat_active: true,
                clock: &clock,
                filters: &mut filters,
                gradient: &empty_grad,
            },
            &mut draw,
        )
        .unwrap();
        let Op::PolygonGradient {
            colors: grad_colors,
            ..
        } = &draw.ops[0]
        else {
            panic!("expected throttle gradient");
        };
        assert_eq!(grad_colors.as_slice(), &colors::THROTTLE);
    }

    // Disengaged without lat_active draws translucent black fallback.
    let mut filters = Filters::default();
    let mut draw = Recorder::default();
    draw_path_polygon(
        PathDraw {
            projected: &path_pts,
            rect: VIEW,
            longitudinal: true,
            experimental: false,
            allow_throttle: true,
            status: Status::Disengaged,
            lat_active: false,
            clock: &clock,
            filters: &mut filters,
            gradient: &empty_grad,
        },
        &mut draw,
    )
    .unwrap();
    assert!(matches!(
        &draw.ops[0],
        Op::PolygonColor { color: c, .. } if *c == color(0, 0, 0, 90)
    ));

    // Experimental mode without enough gradient stops falls back to faint white.
    let mut filters = Filters::default();
    let mut draw = Recorder::default();
    draw_path_polygon(
        PathDraw {
            projected: &path_pts,
            rect: VIEW,
            longitudinal: true,
            experimental: true,
            allow_throttle: true,
            status: Status::Engaged,
            lat_active: true,
            clock: &clock,
            filters: &mut filters,
            gradient: &empty_grad,
        },
        &mut draw,
    )
    .unwrap();
    assert!(matches!(
        &draw.ops[0],
        Op::PolygonColor { color: c, .. } if *c == color(255, 255, 255, 30)
    ));
}

#[test]
fn model_geometry_and_experimental_gradient() {
    let line = |y: f32| -> Vec<ModelPoint> {
        [5., 10., 20., 35., 50., 80.]
            .into_iter()
            .map(|x| ModelPoint([x, y, 0.]))
            .collect()
    };
    let projection = test_projection();
    let mut path = ModelPoints {
        raw: line(0.),
        projected: Vec::new(),
    };
    let mut lanes = [
        ModelPoints {
            raw: line(-3.5),
            projected: Vec::new(),
        },
        ModelPoints {
            raw: line(-1.7),
            projected: Vec::new(),
        },
        ModelPoints {
            raw: line(1.7),
            projected: Vec::new(),
        },
        ModelPoints {
            raw: line(3.5),
            projected: Vec::new(),
        },
    ];
    let mut roads = [
        ModelPoints {
            raw: line(-4.0),
            projected: Vec::new(),
        },
        ModelPoints {
            raw: line(4.0),
            projected: Vec::new(),
        },
    ];
    let probabilities = [1.0_f32; 4];
    let acceleration = [1.0_f32, 0.5, 0.0, -0.5, -1.0, -1.5];
    let clock = DisplayClock::default();
    let mut filters = Filters::default();

    update_geometry(
        GeometryState {
            path: &mut path,
            lanes: &mut lanes,
            roads: &mut roads,
            probabilities: &probabilities,
            acceleration: &acceleration,
            projection: &projection,
            path_height: 1.22,
            clock: &clock,
            filters: &mut filters,
        },
        None,
    )
    .unwrap();

    // All 4 lanes, 2 road edges, and path project into ribbon polygons.
    assert!(lanes.iter().all(|l| !l.projected.is_empty()));
    assert!(roads.iter().all(|r| !r.projected.is_empty()));
    let full_path_len = path.projected.len();
    assert!(full_path_len >= 4);

    // Lane 0 uses width factor 0.12 while lanes 1..3 use 0.16 -> narrower projected ribbon at same x.
    let width_at_first = |pts: &[Point]| (pts[pts.len() - 1].x - pts[0].x).abs();
    assert!(width_at_first(&lanes[0].projected) < width_at_first(&lanes[1].projected));

    // Lead at 10 m clips path max_distance to 20 - min(7, 10) = 13 m, shortening the path polygon.
    update_geometry(
        GeometryState {
            path: &mut path,
            lanes: &mut lanes,
            roads: &mut roads,
            probabilities: &probabilities,
            acceleration: &acceleration,
            projection: &projection,
            path_height: 1.22,
            clock: &clock,
            filters: &mut filters,
        },
        Some(10.0),
    )
    .unwrap();
    assert!(path.projected.len() < full_path_len);

    // Experimental gradient produces matching colors and stops for in-frame path vertices.
    let (grad_colors, grad_stops) =
        build_experimental_gradient(&path.projected, &acceleration, VIEW).unwrap();
    assert_eq!(grad_colors.len(), grad_stops.len());
    assert!(!grad_colors.is_empty());
    assert!(grad_stops.iter().all(|s| (0.0..=1.0).contains(s)));
}
