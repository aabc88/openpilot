//! Unit tests for Mochi screensaver gestures, 13 driving-state expressions,
//! animations, and `Draw`-recorded rendering.
use super::{paint::*, *};
use openpilot_ui_framework::{
    draw::{Ring, TextDraw},
    text::{Font, Measure},
};
use std::cell::Cell;

const VIEW: Rect = Rect {
    x: 0.0,
    y: 0.0,
    width: 536.0,
    height: 240.0,
};

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Fill {
        rect: (f32, f32, f32, f32),
        roundness: f32,
        color: u32,
    },
    RoundedSeg {
        rect: (f32, f32, f32, f32),
        roundness: f32,
        segments: i32,
        color: u32,
    },
    Line {
        start: (f32, f32),
        end: (f32, f32),
        thick: f32,
        color: u32,
    },
    Circle {
        center: (f32, f32),
        radius: f32,
        color: u32,
    },
    CircleLines {
        center: (i32, i32),
        radius: f32,
        color: u32,
    },
    Ring {
        center: (f32, f32),
        inner: f32,
        outer: f32,
        start: f32,
        end: f32,
        segments: i32,
        color: u32,
    },
    DefaultText {
        text: String,
        position: (i32, i32),
        size: i32,
        color: u32,
    },
    Strip {
        points: Vec<(f32, f32)>,
        color: u32,
    },
}

#[derive(Default)]
struct Recorder {
    ops: Vec<Op>,
}

impl Recorder {
    fn lines(&self) -> Vec<((f32, f32), (f32, f32), f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Line {
                    start,
                    end,
                    thick,
                    color,
                } => Some((*start, *end, *thick, *color)),
                _ => None,
            })
            .collect()
    }

    fn circles(&self) -> Vec<((f32, f32), f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Circle {
                    center,
                    radius,
                    color,
                } => Some((*center, *radius, *color)),
                _ => None,
            })
            .collect()
    }

    fn circle_lines(&self) -> Vec<((i32, i32), f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::CircleLines {
                    center,
                    radius,
                    color,
                } => Some((*center, *radius, *color)),
                _ => None,
            })
            .collect()
    }

    fn rings(&self) -> Vec<((f32, f32), f32, f32, f32, f32, i32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Ring {
                    center,
                    inner,
                    outer,
                    start,
                    end,
                    segments,
                    color,
                } => Some((*center, *inner, *outer, *start, *end, *segments, *color)),
                _ => None,
            })
            .collect()
    }

    fn default_texts(&self) -> Vec<(String, (i32, i32), i32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::DefaultText {
                    text,
                    position,
                    size,
                    color,
                } => Some((text.clone(), *position, *size, *color)),
                _ => None,
            })
            .collect()
    }

    fn strips(&self) -> Vec<(&[(f32, f32)], u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Strip { points, color } => Some((points.as_slice(), *color)),
                _ => None,
            })
            .collect()
    }
}

impl Measure for Recorder {
    fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
        Point {
            x: 0.5 * size * text.chars().count() as f32,
            y: size,
        }
    }
}

impl Draw for Recorder {
    fn text(&mut self, _: TextDraw<'_>) -> Result<(), Error> {
        unreachable!("Mochi uses default_text, not atlas text")
    }
    fn rounded(&mut self, rect: Rect, roundness: f32, color: u32) -> Result<(), Error> {
        self.ops.push(Op::Fill {
            rect: (rect.x, rect.y, rect.width, rect.height),
            roundness,
            color,
        });
        Ok(())
    }
    fn rounded_segments(
        &mut self,
        rect: Rect,
        roundness: f32,
        segments: i32,
        color: u32,
        border: bool,
    ) -> Result<(), Error> {
        assert!(!border);
        self.ops.push(Op::RoundedSeg {
            rect: (rect.x, rect.y, rect.width, rect.height),
            roundness,
            segments,
            color,
        });
        Ok(())
    }
    fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        unreachable!("Mochi draws no rectangle borders")
    }
    fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
        unreachable!("Mochi uses no spinner texture")
    }
    fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
        unreachable!("road view owns clipping")
    }
    fn line(&mut self, start: Point, end: Point, thick: f32, color: u32) -> Result<(), Error> {
        self.ops.push(Op::Line {
            start: (start.x, start.y),
            end: (end.x, end.y),
            thick,
            color,
        });
        Ok(())
    }
    fn circle(&mut self, center: Point, radius: f32, color: u32) -> Result<(), Error> {
        self.ops.push(Op::Circle {
            center: (center.x, center.y),
            radius,
            color,
        });
        Ok(())
    }
    fn circle_lines(&mut self, center: (i32, i32), radius: f32, color: u32) -> Result<(), Error> {
        self.ops.push(Op::CircleLines {
            center,
            radius,
            color,
        });
        Ok(())
    }
    fn ring(&mut self, ring: Ring) -> Result<(), Error> {
        self.ops.push(Op::Ring {
            center: (ring.center.x, ring.center.y),
            inner: ring.inner,
            outer: ring.outer,
            start: ring.start,
            end: ring.end,
            segments: ring.segments,
            color: ring.color,
        });
        Ok(())
    }
    fn default_text(
        &mut self,
        text: &str,
        position: (i32, i32),
        size: i32,
        color: u32,
    ) -> Result<(), Error> {
        self.ops.push(Op::DefaultText {
            text: text.to_owned(),
            position,
            size,
            color,
        });
        Ok(())
    }
    fn triangle_strip(&mut self, points: &[Point], color: u32) -> Result<(), Error> {
        self.ops.push(Op::Strip {
            points: points.iter().map(|p| (p.x, p.y)).collect(),
            color,
        });
        Ok(())
    }
}

fn mouse(x: f32, y: f32, pressed: bool, released: bool, down: bool) -> MouseEvent {
    MouseEvent {
        pos: Point { x, y },
        slot: 0,
        pressed,
        released,
        down,
        time: 0.0,
    }
}

fn driving_base() -> DrivingInputs {
    DrivingInputs {
        engaged: true,
        standstill: false,
        v_ego: 15.0,
        a_ego: 0.0,
        actuators_accel: 0.0,
        gear: Gear::Drive,
        fcw: false,
        lane_change: LaneChange::None,
        left_blinker: false,
        right_blinker: false,
    }
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-4,
        "actual={actual} != expected={expected}"
    );
}

#[test]
fn long_press_activates_and_tap_dismisses() {
    let mut mochi = MochiScreensaver::new(10.0);
    // Param poll enables gestures while onroad.
    mochi.step_gesture(true, false, false, 10.0, || true);
    assert!(mochi.gestures_enabled_when(true));
    assert!(!mochi.gestures_enabled_when(false));
    assert!(!mochi.is_active_when(true, false));

    // Press at t=10.1, hold below threshold -> not active yet.
    mochi.on_mouse_event(mouse(200.0, 120.0, true, false, true), true, 10.1);
    mochi.step_gesture(true, false, true, 10.1 + LONG_PRESS_S - 0.01, || true);
    assert!(!mochi.is_active_when(true, false));

    // Hold reaches LONG_PRESS_S -> activates.
    mochi.step_gesture(true, false, true, 10.1 + LONG_PRESS_S, || true);
    assert!(mochi.is_active_when(true, false));

    // Releasing the original hold does not dismiss.
    mochi.on_mouse_event(mouse(200.0, 120.0, false, true, false), true, 11.0);
    assert!(mochi.is_active_when(true, false));

    // Alert temporarily masks rendering, then Mochi returns when alert clears.
    assert!(!mochi.is_active_when(true, true));
    mochi.step_gesture(true, true, false, 11.2, || true);
    assert!(!mochi.is_active_when(true, true));
    assert!(mochi.is_active_when(true, false));

    // A fresh tap dismisses the screensaver without starting a new press.
    mochi.on_mouse_event(mouse(260.0, 100.0, true, false, true), true, 12.0);
    assert!(!mochi.is_active_when(true, false));
    let mut draw = Recorder::default();
    mochi.paint_press_progress(VIEW, 12.2, &mut draw).unwrap();
    assert!(draw.ops.is_empty());
}

#[test]
fn long_press_cancels_on_release_slop_alert_offroad_or_setting_off() {
    let mut mochi = MochiScreensaver::new(0.0);
    mochi.step_gesture(true, false, false, 1.0, || true);

    // 1. Early release cancels hold.
    mochi.on_mouse_event(mouse(100.0, 100.0, true, false, true), true, 1.0);
    mochi.on_mouse_event(mouse(100.0, 100.0, false, true, false), true, 1.3);
    mochi.step_gesture(true, false, true, 2.0, || true);
    assert!(!mochi.is_active_when(true, false));

    // 2. Movement within PRESS_SLOP (28 px) keeps hold; beyond 28 px cancels.
    mochi.on_mouse_event(mouse(100.0, 100.0, true, false, true), true, 2.0);
    mochi.on_mouse_event(mouse(120.0, 119.0, false, false, true), true, 2.1); // hypot = 27.58 <= 28
    mochi.step_gesture(true, false, true, 2.2, || true);
    let mut draw = Recorder::default();
    mochi.paint_press_progress(VIEW, 2.2, &mut draw).unwrap();
    assert_eq!(draw.rings().len(), 2);

    mochi.on_mouse_event(mouse(129.0, 100.0, false, false, true), true, 2.3); // dx = 29 > 28
    let mut draw = Recorder::default();
    mochi.paint_press_progress(VIEW, 2.4, &mut draw).unwrap();
    assert!(draw.ops.is_empty());

    // 3. Alert appearing mid-hold cancels hold.
    mochi.on_mouse_event(mouse(100.0, 100.0, true, false, true), true, 3.0);
    mochi.step_gesture(true, true, true, 3.3, || true);
    mochi.step_gesture(true, false, true, 4.0, || true);
    assert!(!mochi.is_active_when(true, false));

    // 4. left_down becoming false cancels hold.
    mochi.on_mouse_event(mouse(100.0, 100.0, true, false, true), true, 4.0);
    mochi.step_gesture(true, false, false, 4.2, || true);
    mochi.step_gesture(true, false, true, 5.0, || true);
    assert!(!mochi.is_active_when(true, false));

    // 5. Offroad clears active screensaver.
    mochi.on_mouse_event(mouse(100.0, 100.0, true, false, true), true, 5.0);
    mochi.step_gesture(true, false, true, 5.7, || true);
    assert!(mochi.is_active_when(true, false));
    mochi.step_gesture(false, false, false, 5.8, || true);
    assert!(!mochi.is_active_when(true, false));

    // 6. Param poll is throttled to PARAM_POLL_S (1.5 s) and disabling clears active.
    let reads = Cell::new(0_u32);
    let mut mochi = MochiScreensaver::new(10.0);
    mochi.step_gesture(true, false, false, 10.0, || {
        reads.set(reads.get() + 1);
        true
    });
    mochi.step_gesture(true, false, false, 11.4, || {
        reads.set(reads.get() + 1);
        false
    });
    assert_eq!(reads.get(), 1);
    mochi.on_mouse_event(mouse(100.0, 100.0, true, false, true), true, 10.5);
    mochi.step_gesture(true, false, true, 11.2, || {
        reads.set(reads.get() + 1);
        false
    });
    assert!(mochi.is_active_when(true, false));
    assert_eq!(reads.get(), 1);

    // At 10.0 + 1.5 = 11.5, param is re-read as false -> deactivates.
    mochi.step_gesture(true, false, false, 11.5, || {
        reads.set(reads.get() + 1);
        false
    });
    assert_eq!(reads.get(), 2);
    assert!(!mochi.gestures_enabled_when(true));
    assert!(!mochi.is_active_when(true, false));
}

#[test]
fn press_progress_ring_matches_source_geometry() {
    let mut mochi = MochiScreensaver::new(0.0);
    mochi.step_gesture(true, false, false, 0.0, || true);
    mochi.on_mouse_event(mouse(250.0, 110.0, true, false, true), true, 1.0);

    // At progress == 0.0: only the translucent white track ring is drawn.
    let mut draw = Recorder::default();
    mochi.paint_press_progress(VIEW, 1.0, &mut draw).unwrap();
    let rings = draw.rings();
    assert_eq!(rings.len(), 1);
    let expected_outer = 70.0 * (240.0 / 1080.0);
    let expected_inner = expected_outer * 0.87;
    assert_eq!(rings[0].0, (250.0, 110.0));
    close(f64::from(rings[0].1), expected_inner);
    close(f64::from(rings[0].2), expected_outer);
    assert_eq!(
        (rings[0].3, rings[0].4, rings[0].5, rings[0].6),
        (0.0, 360.0, 48, PRESS_TRACK)
    );

    // Halfway through hold: track + 180 deg green arc (-90..90).
    let mut draw = Recorder::default();
    mochi
        .paint_press_progress(VIEW, 1.0 + LONG_PRESS_S * 0.5, &mut draw)
        .unwrap();
    let rings = draw.rings();
    assert_eq!(rings.len(), 2);
    assert_eq!(rings[1].0, (250.0, 110.0));
    assert_eq!(rings[1].3, -90.0);
    close(f64::from(rings[1].4), 90.0);
    assert_eq!(rings[1].6, ENGAGE_GREEN);
}

#[test]
fn all_13_expression_selection_rules_and_priorities() {
    let mut m = MochiScreensaver::new(0.0);

    // 1. Disengage (initial disengaged fallback)
    let mut input = DrivingInputs {
        engaged: false,
        gear: Gear::Drive,
        v_ego: 10.0,
        ..Default::default()
    };
    assert_eq!(m.detect_state(input, 1.0), Expression::Disengage);

    // 2. Engage transition (holds 2.5 s)
    input.engaged = true;
    assert_eq!(m.detect_state(input, 2.0), Expression::Engage);
    assert_eq!(m.detect_state(input, 4.49), Expression::Engage);

    // 3. Driving (after engage transition expires)
    assert_eq!(m.detect_state(input, 4.5), Expression::Driving);

    // 4. Disengage transition (holds 3.5 s)
    input.engaged = false;
    assert_eq!(m.detect_state(input, 5.0), Expression::Disengage);
    assert_eq!(m.detect_state(input, 8.4), Expression::Disengage);

    // Re-engage past transition window for steady-state priority checks.
    input.engaged = true;
    let _ = m.detect_state(input, 10.0);
    assert_eq!(m.detect_state(input, 13.0), Expression::Driving);

    // 5. Waiting (engaged + Drive + standstill)
    let mut wait = driving_base();
    wait.standstill = true;
    wait.v_ego = 0.0;
    assert_eq!(m.detect_state(wait, 14.0), Expression::Waiting);
    // Standstill in non-Drive is Driving, not Waiting.
    wait.gear = Gear::Other;
    assert_eq!(m.detect_state(wait, 14.1), Expression::Driving);
    wait.gear = Gear::Drive;
    assert_eq!(m.detect_state(wait, 14.2), Expression::Waiting);

    // 6. Start (launch from standstill with v_ego > 0.3 in Drive, holds 2.5 s)
    let mut launch = driving_base();
    launch.v_ego = 0.5;
    assert_eq!(m.detect_state(launch, 15.0), Expression::Start);
    assert_eq!(m.detect_state(launch, 17.4), Expression::Start);
    assert_eq!(m.detect_state(launch, 17.5), Expression::Driving);

    // 7 & 8. BlinkLeft / BlinkRight (hazards ignored)
    let mut blink = driving_base();
    blink.left_blinker = true;
    assert_eq!(m.detect_state(blink, 20.0), Expression::BlinkLeft);
    blink.left_blinker = false;
    blink.right_blinker = true;
    assert_eq!(m.detect_state(blink, 20.1), Expression::BlinkRight);
    blink.left_blinker = true;
    assert_eq!(m.detect_state(blink, 20.2), Expression::Driving);

    // 9 & 10. LaneLeft / LaneRight (engaged only; beats blinkers)
    let mut lc = driving_base();
    lc.right_blinker = true;
    lc.lane_change = LaneChange::Left;
    assert_eq!(m.detect_state(lc, 21.0), Expression::LaneLeft);
    lc.lane_change = LaneChange::Right;
    assert_eq!(m.detect_state(lc, 21.1), Expression::LaneRight);
    // Disengaged lane_change falls through to blinker.
    lc.engaged = false;
    assert_eq!(m.detect_state(lc, 21.2), Expression::BlinkRight);

    // Re-engage past transition.
    let _ = m.detect_state(driving_base(), 25.0);
    assert_eq!(m.detect_state(driving_base(), 28.0), Expression::Driving);

    // 11. Accel (v_ego > 2.0 and a_ego > 1.4 or engaged && actuators_accel > 1.4)
    let mut acc = driving_base();
    acc.a_ego = 1.5;
    assert_eq!(m.detect_state(acc, 30.0), Expression::Accel);
    acc.a_ego = 0.0;
    acc.actuators_accel = 1.5;
    assert_eq!(m.detect_state(acc, 30.1), Expression::Accel);
    acc.v_ego = 2.0;
    assert_eq!(m.detect_state(acc, 30.2), Expression::Driving);

    // 12. Decel (v_ego > 2.0 and a_ego < -1.5 or engaged && actuators_accel < -1.8)
    let mut dec = driving_base();
    dec.a_ego = -1.6;
    assert_eq!(m.detect_state(dec, 31.0), Expression::Decel);
    dec.a_ego = 0.0;
    dec.actuators_accel = -1.9;
    assert_eq!(m.detect_state(dec, 31.1), Expression::Decel);
    dec.v_ego = 2.0;
    assert_eq!(m.detect_state(dec, 31.2), Expression::Driving);

    // 13. Emergency (FCW, or v_ego > 1.0 && (a_ego < -3.2 || engaged && actuators_accel < -3.0))
    let mut emg = driving_base();
    emg.fcw = true;
    emg.v_ego = 0.0;
    assert_eq!(m.detect_state(emg, 32.0), Expression::Emergency);
    emg.fcw = false;
    emg.v_ego = 1.1;
    emg.a_ego = -3.3;
    assert_eq!(m.detect_state(emg, 32.1), Expression::Emergency);
    emg.a_ego = 0.0;
    emg.actuators_accel = -3.1;
    assert_eq!(m.detect_state(emg, 32.2), Expression::Emergency);
    emg.engaged = false;
    assert_eq!(m.detect_state(emg, 32.3), Expression::Disengage);

    // Park beats emergency; Reverse beats everything.
    let mut park = driving_base();
    park.fcw = true;
    park.gear = Gear::Park;
    assert_eq!(m.detect_state(park, 35.0), Expression::Disengage);
    park.gear = Gear::Reverse;
    assert_eq!(m.detect_state(park, 35.1), Expression::Reverse);
}

#[test]
fn motion_offsets_match_source_formulas() {
    let t = 1.25;
    let (lx, ly, ls) = motion_for(Expression::LaneLeft, t);
    let (rx, ry, rs) = motion_for(Expression::LaneRight, t);
    close(lx, -rx);
    close(ly, ry);
    assert_eq!((ls, rs), (1.0, 1.0));

    let (ax, ay, as_) = motion_for(Expression::Accel, t);
    assert!(ay <= 0.0);
    assert!(as_ >= 1.0);
    close(ax, (t * 5.2).sin() * 3.0);

    let (dx, dy, ds) = motion_for(Expression::Driving, t);
    close(dx, 3.0 * (t * 1.1).sin());
    close(dy, 5.5 * (t * 1.8).sin());
    assert_eq!(ds, 1.0);
}

/// Every triangle emitted in a `DrawTriangleStrip` must be CCW in screen
/// Y-down coordinates (negative 2D cross product), matching raylib.
fn assert_strip_winding_ccw(points: &[(f32, f32)]) {
    assert!(points.len() >= 3);
    for i in 2..points.len() {
        let (a, b, c) = if i % 2 == 0 {
            (points[i], points[i - 2], points[i - 1])
        } else {
            (points[i], points[i - 1], points[i - 2])
        };
        let cross = (f64::from(b.0) - f64::from(a.0)) * (f64::from(c.1) - f64::from(a.1))
            - (f64::from(b.1) - f64::from(a.1)) * (f64::from(c.0) - f64::from(a.0));
        assert!(
            cross < 0.0,
            "triangle {i} in strip is not CCW in screen space: cross={cross}"
        );
    }
}

#[test]
fn draw_recording_covers_all_13_expressions_blink_and_winding() {
    let all = [
        Expression::Driving,
        Expression::Engage,
        Expression::Disengage,
        Expression::Start,
        Expression::Waiting,
        Expression::Accel,
        Expression::Decel,
        Expression::Emergency,
        Expression::LaneLeft,
        Expression::LaneRight,
        Expression::BlinkLeft,
        Expression::BlinkRight,
        Expression::Reverse,
    ];
    for expr in all {
        let mut draw = Recorder::default();
        draw_screensaver(&mut draw, VIEW, expr, 0.25).unwrap();
        assert_eq!(
            draw.ops[0],
            Op::Fill {
                rect: (0.0, 0.0, 536.0, 240.0),
                roundness: 0.0,
                color: BLACK,
            },
            "{expr:?} must start with black full-screen backdrop"
        );
        assert!(draw.ops.len() > 1, "{expr:?} must draw face primitives");
        for (strip, _) in draw.strips() {
            assert_strip_winding_ccw(strip);
        }
    }

    // Driving: open eyes at t=1.0 -> 2 white eye ellipses + 4 eye circles + 3 quads (36 lines + 6 caps).
    let mut open = Recorder::default();
    draw_screensaver(&mut open, VIEW, Expression::Driving, 1.0).unwrap();
    assert_eq!(open.strips().len(), 2);
    assert_eq!(open.lines().len(), 36);
    assert_eq!(open.circles().len(), 4 + 6);

    // Blink window: 3.25 < (now % 3.4) < 3.38 -> 0 ellipses, +2 eye blink lines, -4 pupil/glint circles.
    let mut blink = Recorder::default();
    draw_screensaver(&mut blink, VIEW, Expression::Driving, 3.30).unwrap();
    assert_eq!(blink.strips().len(), 0);
    let blink_lines = blink.lines();
    assert_eq!(blink_lines.len(), 38);
    // Two horizontal blink lines (thick 10, span 68 px) sit between brow quads (24) and mouth quad (12).
    assert_eq!((blink_lines[24].0).1, (blink_lines[24].1).1);
    close(f64::from((blink_lines[24].1).0 - (blink_lines[24].0).0), 68.0);
    assert_eq!(blink_lines[24].2, 10.0);
    assert_eq!(blink.circles().len(), 6);

    // Reverse: amber badge + "R" text + circle_lines mouth.
    let mut rev = Recorder::default();
    draw_screensaver(&mut rev, VIEW, Expression::Reverse, 1.0).unwrap();
    let texts = rev.default_texts();
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].0, "R");
    assert_eq!(texts[0].3, INK);
    assert_eq!(rev.circle_lines().len(), 1);

    // Disengage: 3 floating "Z" texts + yawn ellipse.
    let mut sleep = Recorder::default();
    draw_screensaver(&mut sleep, VIEW, Expression::Disengage, 1.0).unwrap();
    let texts = sleep.default_texts();
    assert_eq!(texts.len(), 3);
    assert!(texts.iter().all(|t| t.0 == "Z"));
    assert_eq!(sleep.strips().len(), 1);

    // Waiting: rounded traffic light body + red/yellow/green lights.
    let mut wait = Recorder::default();
    draw_screensaver(&mut wait, VIEW, Expression::Waiting, 1.0).unwrap();
    assert!(wait.ops.iter().any(|op| match op {
        Op::RoundedSeg {
            rect,
            roundness,
            segments,
            color,
        } => {
            *segments == 8
                && *color == TL_BODY
                && (*roundness - 0.4).abs() < 1e-6
                && (rect.2 - 28.0).abs() < 1e-4
                && (rect.3 - 80.0).abs() < 1e-4
        }
        _ => false,
    }));
    assert!(wait.circles().iter().any(|c| c.2 == RED_LIGHT));
    assert!(wait.circles().iter().any(|c| c.2 == TL_DIM_Y));
    assert!(wait.circles().iter().any(|c| c.2 == TL_DIM_G));

    // Accel: 2 stars (20 yellow triangles) + 2 sparkles (8 yellow-alpha triangles).
    let mut accel = Recorder::default();
    draw_screensaver(&mut accel, VIEW, Expression::Accel, 1.0).unwrap();
    assert_eq!(accel.strips().len(), 28);

    // Emergency: 2 sweat drops (2 triangles + 2 circles) + 4 eye lines + 16 wavy mouth lines.
    let mut emg = Recorder::default();
    draw_screensaver(&mut emg, VIEW, Expression::Emergency, 1.0).unwrap();
    assert_eq!(emg.strips().len(), 2);
    assert_eq!(emg.lines().len(), 20);
    assert_eq!(emg.circles().len(), 2);

    // BlinkRight: amber dot on when int(now * 2.5) % 2 == 0 (now=0.1 -> 0), off when odd (now=0.5 -> 1).
    let mut br_on = Recorder::default();
    draw_screensaver(&mut br_on, VIEW, Expression::BlinkRight, 0.1).unwrap();
    assert!(br_on.circles().iter().any(|c| c.2 == AMBER));
    let mut br_off = Recorder::default();
    draw_screensaver(&mut br_off, VIEW, Expression::BlinkRight, 0.5).unwrap();
    assert!(!br_off.circles().iter().any(|c| c.2 == AMBER));

    // Decel: 2 wide eye ellipses + 2 brow lines + circle_lines mouth.
    let mut decel = Recorder::default();
    draw_screensaver(&mut decel, VIEW, Expression::Decel, 1.0).unwrap();
    assert_eq!(decel.strips().len(), 2);
    assert_eq!(decel.lines().len(), 2);
    assert_eq!(decel.circle_lines().len(), 1);

    // Engage: green status dot + 2 eye ellipses + 3 straight lines (2 brows + mouth).
    let mut engage = Recorder::default();
    draw_screensaver(&mut engage, VIEW, Expression::Engage, 1.0).unwrap();
    assert!(engage.circles().iter().any(|c| c.2 == ENGAGE_GREEN));
    assert_eq!(engage.strips().len(), 2);
    assert_eq!(engage.lines().len(), 3);

    // Start: 3 sparkles (12 triangles) + pink tongue ellipse.
    let mut start = Recorder::default();
    draw_screensaver(&mut start, VIEW, Expression::Start, 1.0).unwrap();
    assert_eq!(start.strips().len(), 13);
    assert!(start.strips().iter().any(|(_, c)| *c == TONGUE_PINK));
}
