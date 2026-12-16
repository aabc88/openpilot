//! Unit tests for the NewUi 3 robot face (`model`, `music`, `paint`, and
//! `RobotFace`), including `Draw`-recording tests without a GPU window.

use super::{
    model::{
        clamp, ease_in_out_sine, ease_out_back, ease_out_cubic, eye_span_arrays, eye_spans, fbm,
        fract, lerp, vnoise, Behavior, Event, EyeShape, FaceInputs, FaceModel, Mood, Particle,
        ParticleKind, Rng, Spring, SpringId,
    },
    music::{
        BeatTracker, PhoneMusic, SteadyBeat, ENV_HZ, PHONE_CHECK_S, PHONE_SETTLE_S, PHONE_STALE_S,
        RATE, STEADY_PERIOD,
    },
    paint::{self, glow_rgba_128, paint_face, GLOW_TEX_SIZE},
    replaces_view, RobotFace,
};
use openpilot_ui_framework::{
    draw::{Draw, ImageDraw, Ring, TextDraw},
    geometry::{Point, Rect},
    text::{Font, Measure},
    Error,
};
use std::{f64::consts::PI, fs};

const VIEW: Rect = Rect {
    x: 0.0,
    y: 0.0,
    width: 536.0,
    height: 240.0,
};

#[derive(Clone, Debug)]
enum Op {
    Fill {
        rect: Rect,
        color: u32,
    },
    Strip {
        count: usize,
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
    Ring {
        center: (f32, f32),
        inner: f32,
        outer: f32,
        start: f32,
        end: f32,
        color: u32,
    },
    Text {
        text: String,
        position: (f32, f32),
        size: f32,
        color: u32,
        font: Font,
    },
    Image {
        id: u32,
        destination: Rect,
        tint: u32,
    },
    Scissor(Option<Rect>),
}

#[derive(Default)]
struct Recorder {
    ops: Vec<Op>,
}

impl Recorder {
    fn strips(&self) -> Vec<(usize, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Strip { count, color } => Some((*count, *color)),
                _ => None,
            })
            .collect()
    }

    fn rings(&self) -> Vec<((f32, f32), f32, f32, f32, f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Ring {
                    center,
                    inner,
                    outer,
                    start,
                    end,
                    color,
                } => Some((*center, *inner, *outer, *start, *end, *color)),
                _ => None,
            })
            .collect()
    }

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

    fn texts(&self) -> Vec<(String, (f32, f32), f32, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Text {
                    text,
                    position,
                    size,
                    color,
                    font,
                } => {
                    assert_eq!(*font, paint::FONT);
                    Some((text.clone(), *position, *size, *color))
                }
                _ => None,
            })
            .collect()
    }

    fn images(&self) -> Vec<(u32, Rect, u32)> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Image {
                    id,
                    destination,
                    tint,
                } => Some((*id, *destination, *tint)),
                _ => None,
            })
            .collect()
    }

    fn scissors(&self) -> Vec<Option<Rect>> {
        self.ops
            .iter()
            .filter_map(|op| match op {
                Op::Scissor(r) => Some(*r),
                _ => None,
            })
            .collect()
    }
}

impl Measure for Recorder {
    fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
        Point {
            x: 0.55 * size * (text.chars().count() as f32),
            y: size,
        }
    }
}

impl Draw for Recorder {
    fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
        self.ops.push(Op::Text {
            text: text.text.into(),
            position: (text.position.x, text.position.y),
            size: text.size,
            color: text.color,
            font: text.font,
        });
        Ok(())
    }

    fn rounded(&mut self, rect: Rect, roundness: f32, color: u32) -> Result<(), Error> {
        assert_eq!(roundness, 0.0);
        self.ops.push(Op::Fill { rect, color });
        Ok(())
    }

    fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
        unreachable!("robot face uses triangle_strip for rounded outlines")
    }

    fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
        unreachable!("robot face uses no spinner texture")
    }

    fn scissor(&mut self, rect: Option<Rect>) -> Result<(), Error> {
        self.ops.push(Op::Scissor(rect));
        Ok(())
    }

    fn triangle_strip(&mut self, points: &[Point], color: u32) -> Result<(), Error> {
        assert!(points.len() >= 3);
        self.ops.push(Op::Strip {
            count: points.len(),
            color,
        });
        Ok(())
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

    fn ring(&mut self, ring: Ring) -> Result<(), Error> {
        self.ops.push(Op::Ring {
            center: (ring.center.x, ring.center.y),
            inner: ring.inner,
            outer: ring.outer,
            start: ring.start,
            end: ring.end,
            color: ring.color,
        });
        Ok(())
    }

    fn image(&mut self, image: ImageDraw) -> Result<(), Error> {
        self.ops.push(Op::Image {
            id: image.id,
            destination: image.destination,
            tint: image.tint,
        });
        Ok(())
    }
}

fn close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "{actual} != {expected} (tol {tol})"
    );
}

fn step_model(model: &mut FaceModel, inp: &FaceInputs, seconds: f64) {
    let dt = 0.05;
    let steps = (seconds / dt).round() as usize;
    for _ in 0..steps {
        model.update(dt, inp);
    }
}

fn settled_idle_model() -> FaceModel {
    let mut model = FaceModel::new(Rng::from_seed(42));
    let inp = FaceInputs {
        session: 1,
        v_ego: 5.0,
        ..FaceInputs::default()
    };
    // Let the initial `hello` choreography finish and settle to Idle.
    step_model(&mut model, &inp, 2.5);
    model
}

#[test]
fn only_new_ui_3_replaces_the_onroad_view() {
    assert!(replaces_view(true, 3));
    for mode in [0, 1, 2, 4] {
        assert!(!replaces_view(true, mode), "mode={mode}");
    }
    assert!(!replaces_view(false, 3));
}

#[test]
fn math_helpers_and_spring_step_match_source() {
    close(clamp(-2.0, 0.0, 1.0), 0.0, 1e-12);
    close(clamp(0.4, 0.0, 1.0), 0.4, 1e-12);
    close(clamp(3.0, 0.0, 1.0), 1.0, 1e-12);
    close(lerp(10.0, 20.0, 0.25), 12.5, 1e-12);
    close(fract(3.75), 0.75, 1e-12);
    close(fract(-0.25), 0.75, 1e-12);
    close(ease_out_cubic(0.0), 0.0, 1e-12);
    close(ease_out_cubic(0.5), 0.875, 1e-12);
    close(ease_out_cubic(1.0), 1.0, 1e-12);
    close(ease_in_out_sine(0.0), 0.0, 1e-12);
    close(ease_in_out_sine(0.5), 0.5, 1e-12);
    close(ease_in_out_sine(1.0), 1.0, 1e-12);
    close(ease_out_back(0.0), 0.0, 1e-9);
    close(ease_out_back(1.0), 1.0, 1e-9);
    assert!(ease_out_back(0.7) > 1.0, "ease_out_back overshoots");

    let n = vnoise(1.25, 3.0);
    assert!((-1.0..=1.0).contains(&n));
    let f = fbm(2.5, 4.0);
    assert!((-1.0..=1.0).contains(&f));

    let mut s = Spring::new(0.0, 100.0, 0.7);
    s.t = 1.0;
    for _ in 0..240 {
        s.step(1.0 / 120.0);
    }
    close(s.v, 1.0, 1e-3);
    close(s.vel, 0.0, 1e-2);
}

#[test]
fn eye_span_arrays_cover_open_lids_smile_tilt_and_closed() {
    let open = eye_span_arrays(-110.0, -6.0, 90.0, 104.0, 3.2, 0.0, 0.0, 0.0, 0.0, 0.0, -1, 36);
    assert_eq!(open.x.len(), 37);
    let visible_open = open.visible.iter().filter(|&&v| v).count();
    assert!(visible_open >= 35);
    // Symmetric around cx = -110.
    close(open.x[0], -155.0, 1e-9);
    close(open.x[18], -110.0, 1e-9);
    close(open.x[36], -65.0, 1e-9);
    close(open.bottom[18] - open.top[18], 104.0, 1e-9);

    // Upper lid at 0.5 cuts the top half.
    let half = eye_spans(-110.0, -6.0, 90.0, 104.0, 3.2, 0.5, 0.0, 0.0, 0.0, 0.0, -1, 36);
    assert!(half.iter().any(|&(_, _, _, lid)| lid));
    let mid_half = half[half.len() / 2];
    close(mid_half.1, -6.0, 1e-6);

    // Smile lifts the middle of the lower lid into a crescent.
    let smile = eye_span_arrays(0.0, 0.0, 100.0, 100.0, 3.2, 0.0, 0.45, 0.0, 1.0, 0.0, -1, 36);
    assert!(smile.bottom[18] < smile.bottom[4]);

    // Tilt mirrors between left (-1) and right (+1) eyes.
    let left_tilt = eye_span_arrays(0.0, 0.0, 100.0, 100.0, 3.2, 0.4, 0.0, 0.5, 0.0, 0.0, -1, 36);
    let right_tilt = eye_span_arrays(0.0, 0.0, 100.0, 100.0, 3.2, 0.4, 0.0, 0.5, 0.0, 0.0, 1, 36);
    close(left_tilt.top[4], right_tilt.top[32], 1e-9);

    // Fully closed eye has zero visible spans.
    let shut = eye_spans(0.0, 0.0, 90.0, 100.0, 3.2, 1.0, 0.1, 0.0, 0.0, 0.0, -1, 36);
    assert!(shut.is_empty());
}

#[test]
fn session_start_engage_disengage_and_speed_intro() {
    let mut model = FaceModel::new(Rng::from_seed(1));
    let mut inp = FaceInputs {
        session: 10,
        v_ego: 10.0,
        ..FaceInputs::default()
    };
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Hello));
    step_model(&mut model, &inp, 2.5);
    assert_eq!(model.mood, Mood::Idle);

    // Engage with a set speed: hop -> stars -> happy -> focus + speed intro.
    inp.engaged = true;
    inp.set_speed = 80.0;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Engage));
    assert!(model
        .parts
        .iter()
        .any(|p| p.kind == ParticleKind::Speed && (p.value - 80.0).abs() < 1e-6 && p.direction == 0));

    step_model(&mut model, &inp, 0.2);
    assert_eq!(model.mood, Mood::Happy);
    assert!(model.clock < model.star_until);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Spark));

    step_model(&mut model, &inp, 2.0);
    assert_eq!(model.mood, Mood::Focus);
    assert!(model.spring(SpringId::Drive).v > 0.8);
    assert!(model.spring(SpringId::Hands).v > 0.8);
    assert!(model.spring(SpringId::Green).v > 0.6);

    // Disengage -> sigh + sweat + wheel retracts.
    inp.engaged = false;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Disengage));
    assert_eq!(model.mood, Mood::Sigh);
    step_model(&mut model, &inp, 0.35);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Sweat));
    step_model(&mut model, &inp, 1.5);
    assert_eq!(model.mood, Mood::Idle);
    assert!(model.spring(SpringId::Drive).v < 0.2);
}

#[test]
fn hard_brake_and_dm_alert_priorities_and_speed_cut() {
    let mut model = settled_idle_model();
    let mut inp = FaceInputs {
        session: 1,
        engaged: true,
        v_ego: 20.0,
        set_speed: 90.0,
        ..FaceInputs::default()
    };
    step_model(&mut model, &inp, 2.0);

    // Trigger set-speed change, then immediately hard brake -> cuts speed display.
    inp.set_speed = 100.0;
    model.update(0.05, &inp);
    assert!(model
        .parts
        .iter()
        .any(|p| p.kind == ParticleKind::Speed && p.direction == 1));

    inp.a_ego = -4.2;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Brake));
    // Speed particle life is cut down to at most age + 0.3.
    let sp = model
        .parts
        .iter()
        .find(|p| p.kind == ParticleKind::Speed)
        .unwrap();
    assert!(sp.life <= sp.age + 0.35);

    step_model(&mut model, &inp, 0.15);
    assert_eq!(model.mood, Mood::Surprised);
    assert!(model.spring(SpringId::Red).t >= 0.99);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Bang));
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Skid));

    // DM alert sets worried + whistle, clear spawns phew puffs.
    inp.a_ego = 0.0;
    inp.dm_alert = true;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Dm));
    assert_eq!(model.mood, Mood::Worried);
    assert_eq!(model.spring(SpringId::PWhistle).t, 1.0);

    inp.dm_alert = false;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::DmClear));
    assert_eq!(model.spring(SpringId::PWhistle).t, 0.0);
    step_model(&mut model, &inp, 0.5);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Puff));
}

#[test]
fn sleep_stages_and_wake_on_go_lead_and_music() {
    let mut model = settled_idle_model();
    let mut inp = FaceInputs {
        session: 1,
        standstill: true,
        v_ego: 0.0,
        ..FaceInputs::default()
    };
    // Stand still past DROWSY_AFTER_S (45 s) -> sleep_stage 1 (drowsy).
    step_model(&mut model, &inp, 46.0);
    assert_eq!(model.sleep_stage, 1);
    assert_eq!(model.mood, Mood::Drowsy);

    // Wait past 7.3 s -> falls asleep (stage 2) with nightcap and Z particles.
    step_model(&mut model, &inp, 9.0);
    assert_eq!(model.sleep_stage, 2);
    assert_eq!(model.mood, Mood::Asleep);
    assert_eq!(model.spring(SpringId::PNightcap).t, 1.0);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Z));

    // Music wakes it from sleep and puts on headphones.
    inp.music_on = true;
    inp.music_beats = vec![0.8];
    model.update(0.05, &inp);
    assert_eq!(model.sleep_stage, 0);
    assert_eq!(model.mood, Mood::Vibe);
    assert_eq!(model.spring(SpringId::PPhones).t, 1.0);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Note));

    // Put it back to sleep, then wake on moving off (`Go`).
    inp.music_on = false;
    inp.music_beats.clear();
    step_model(&mut model, &inp, 56.0);
    assert_eq!(model.sleep_stage, 2);
    inp.standstill = false;
    inp.v_ego = 2.0;
    model.update(0.05, &inp);
    assert_eq!(model.sleep_stage, 0);
    assert_eq!(model.last_event, Some(Event::Go));
    assert_eq!(model.mood, Mood::Surprised);
}

#[test]
fn driving_events_blinkers_hazard_lane_bsm_seatbelt_reverse_park_curve_effort() {
    let mut model = settled_idle_model();
    let mut inp = FaceInputs {
        session: 1,
        engaged: true,
        v_ego: 18.0,
        gear: "drive".into(),
        ..FaceInputs::default()
    };
    step_model(&mut model, &inp, 2.2);

    // Right blinker spawns chevrons.
    inp.right_blinker = true;
    step_model(&mut model, &inp, 1.0);
    assert_eq!(model.signal, 1);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Chev));

    // Blindspot on signalled side triggers BSM recoil + bang.
    inp.blindspot_right = true;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Bsm));
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Bang));

    // Hazard lights cancel directional signal and raise beacon.
    inp.blindspot_right = false;
    inp.left_blinker = true;
    inp.hazard = true;
    step_model(&mut model, &inp, 2.2);
    assert_eq!(model.signal, 0);
    assert_eq!(model.spring(SpringId::PBeacon).t, 1.0);

    // Clear hazard; lane change starting -> streaks; finishing -> off -> lane_done.
    inp.left_blinker = false;
    inp.right_blinker = false;
    inp.hazard = false;
    step_model(&mut model, &inp, 2.6);
    inp.lane_phase = 1;
    inp.lane_dir = 1;
    step_model(&mut model, &inp, 0.25);
    assert_eq!(model.last_event, Some(Event::LaneGo));
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Streak));
    inp.lane_phase = 2;
    model.update(0.05, &inp);
    inp.lane_phase = 0;
    step_model(&mut model, &inp, 1.8);
    assert_eq!(model.last_event, Some(Event::LaneDone));

    // Seatbelt unlatched raises buckle prop.
    step_model(&mut model, &inp, 1.5);
    inp.seatbelt_off = true;
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Seatbelt));
    assert_eq!(model.spring(SpringId::PBuckle).t, 1.0);
    inp.seatbelt_off = false;
    step_model(&mut model, &inp, 2.7);

    // High steering torque builds continuous effort.
    inp.steer_torque = 0.95;
    step_model(&mut model, &inp, 1.0);
    assert!(model.effort > 0.85);
    assert_eq!(model.effort_side, 1);
    inp.steer_torque = 0.0;
    step_model(&mut model, &inp, 2.0);
    assert!(model.effort < 0.15);

    // Fast curve sustained >= 0.8 s spawns wind.
    inp.lat_accel = 2.8;
    step_model(&mut model, &inp, 1.0);
    assert_eq!(model.last_event, Some(Event::Curve));
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Wind));
    inp.lat_accel = 0.0;
    step_model(&mut model, &inp, 2.0);

    // Reverse -> beep; Park -> park reaction.
    inp.v_ego = 0.0;
    inp.engaged = false;
    step_model(&mut model, &inp, 2.0);
    inp.gear = "reverse".into();
    step_model(&mut model, &inp, 0.5);
    assert_eq!(model.last_event, Some(Event::Reverse));
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Beep));
    step_model(&mut model, &inp, 2.2);
    inp.gear = "park".into();
    model.update(0.05, &inp);
    assert_eq!(model.last_event, Some(Event::Park));
}

#[test]
fn blink_asymmetry_double_blink_and_behaviors() {
    let mut model = settled_idle_model();
    let inp = FaceInputs {
        session: 1,
        v_ego: 5.0,
        ..FaceInputs::default()
    };
    model.start_blink(1.0, 1.0, true);
    model.update(0.01, &inp);
    assert!(model.blink_l > 0.0);
    assert_eq!(model.blink_r, 0.0, "right eye lags left by 12 ms");
    model.update(0.05, &inp);
    assert!(model.blink_r > 0.0);
    // Finish blink and verify short double-blink timer.
    step_model(&mut model, &inp, 0.35);
    assert!(model.blink_timer <= 0.1);

    // Run Love behavior -> heart eye shape & heart particles, then clears cleanly.
    model.run_behavior(Behavior::Love);
    assert_eq!(model.eye_shape, Some(EyeShape::Heart));
    step_model(&mut model, &inp, 0.5);
    assert!(model.parts.iter().any(|p| p.kind == ParticleKind::Heart));
    step_model(&mut model, &inp, 2.0);
    assert_eq!(model.eye_shape, None);
    assert_eq!(model.behavior, None);
}

#[test]
fn phone_music_handles_missing_corrupt_stale_and_settle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("navdy-feedback.json");

    // Missing file -> false.
    let mut phone = PhoneMusic::with_path(&path);
    assert!(!phone.playing(100.0));

    // Corrupt JSON -> false.
    fs::write(&path, b"{not json").unwrap();
    assert!(!phone.playing(102.0));

    // Non-boolean `playing` (`1` or `"true"`) -> false.
    let path_wrong = dir.path().join("wrong-type.json");
    fs::write(
        &path_wrong,
        r#"{"receivedAt": 100.0, "feedback": {"music": {"playing": 1}}}"#,
    )
    .unwrap();
    let mut phone_wrong = PhoneMusic::with_path(&path_wrong);
    assert!(!phone_wrong.playing(100.0));
    assert!(!phone_wrong.playing(105.0));

    // Valid playing JSON: must hold for PHONE_SETTLE_S (1.5 s) before reporting true.
    let path_ok = dir.path().join("playing.json");
    fs::write(
        &path_ok,
        r#"{"receivedAt": 200.0, "feedback": {"music": {"playing": true}}}"#,
    )
    .unwrap();
    let mut phone_ok = PhoneMusic::with_path(&path_ok);
    assert!(!phone_ok.playing(200.0));
    assert!(!phone_ok.playing(200.0 + PHONE_SETTLE_S - 0.1));
    assert!(phone_ok.playing(200.0 + PHONE_SETTLE_S));

    // Stale (> PHONE_STALE_S = 10 s old) -> immediately false.
    assert!(!phone_ok.playing(200.0 + PHONE_STALE_S + 0.1));

    // Removing file clears playing on next check interval.
    let path_rm = dir.path().join("removed.json");
    fs::write(
        &path_rm,
        r#"{"receivedAt": 300.0, "feedback": {"music": {"playing": true}}}"#,
    )
    .unwrap();
    let mut phone_rm = PhoneMusic::with_path(&path_rm);
    assert!(!phone_rm.playing(300.0));
    assert!(phone_rm.playing(302.0));
    fs::remove_file(&path_rm).unwrap();
    assert!(!phone_rm.playing(302.0 + PHONE_CHECK_S + 0.1));
}

#[test]
fn steady_beat_and_beat_tracker_detect_120_bpm_and_ignore_silence() {
    let mut steady = SteadyBeat::default();
    assert!(steady.advance(0.25).is_empty());
    let hits = steady.advance(0.25);
    assert_eq!(hits.len(), 1);
    close(hits[0], 0.6, 1e-9);
    assert_eq!(steady.advance(STEADY_PERIOD * 2.0).len(), 2);

    // Silence must never lock.
    let mut silent = BeatTracker::new();
    let zeros = vec![0i16; 800];
    for _ in 0..160 {
        silent.feed_i16(&zeros, 0.0);
        assert!(silent.advance(0.05).is_empty());
    }
    assert!(!silent.locked);

    // Synthetic 120 BPM bass drum bursts (0.5 s period, 60 Hz decaying sine).
    let mut tracker = BeatTracker::new();
    let chunk_samples = 800usize; // 50 ms at 16 kHz
    let total_chunks = 220usize; // 11 seconds
    let mut sample_idx = 0usize;
    let mut beat_hits = 0usize;
    for _ in 0..total_chunks {
        let mut pcm = Vec::with_capacity(chunk_samples);
        for _ in 0..chunk_samples {
            let t = (sample_idx as f64) / RATE;
            let beat_t = t % 0.5;
            let env = (-beat_t * 32.0).exp();
            let sig = if beat_t < 0.12 {
                env * (2.0 * PI * 75.0 * beat_t).sin() * 0.85
            } else {
                0.0
            };
            pcm.push((sig * 32767.0) as i16);
            sample_idx += 1;
        }
        tracker.feed_i16(&pcm, 0.0);
        beat_hits += tracker.advance(0.05).len();
    }
    assert!(tracker.locked, "tracker should lock onto steady 120 BPM kicks (conf={})", tracker.conf);
    close(tracker.bpm(), 120.0, 4.0);
    assert!(beat_hits > 0);
    close(ENV_HZ, 62.5, 1e-12);

    tracker.reset();
    assert!(!tracker.locked);
    assert_eq!(tracker.onsets, 0);
}

#[test]
fn idle_face_draws_black_fill_glow_and_banded_eyes() {
    let model = settled_idle_model();
    let mut draw = Recorder::default();
    paint_face(&model, VIEW, Some(42), &mut draw).unwrap();

    // First op is black background fill covering VIEW.
    match draw.ops[0] {
        Op::Fill { rect, color } => {
            assert_eq!(
                (rect.x, rect.y, rect.width, rect.height),
                (VIEW.x, VIEW.y, VIEW.width, VIEW.height)
            );
            assert_eq!(color, crate::paint::color(0, 0, 0, 255));
        }
        ref other => panic!("expected black Fill, got {other:?}"),
    }
    // 2 eyes * (7 glow layers + 12 gradient bands + 2 catchlight ellipses) = 42 strips.
    assert!(draw.strips().len() >= 2 * (7 + 12));
    // Idle (disengaged) has no steering wheel rings.
    assert!(draw.rings().is_empty());
}

#[test]
fn engaged_face_draws_wheel_hands_and_star_or_heart_eyes() {
    let mut model = settled_idle_model();
    let inp = FaceInputs {
        session: 1,
        engaged: true,
        v_ego: 15.0,
        steer_deg: 20.0,
        ..FaceInputs::default()
    };
    step_model(&mut model, &inp, 0.25);
    // During engage hop, star eyes are active and wheel is rising.
    let mut draw = Recorder::default();
    paint_face(&model, VIEW, Some(42), &mut draw).unwrap();
    let rings = draw.rings();
    assert!(!rings.is_empty(), "steering wheel should draw rings");
    assert_eq!((rings[0].3, rings[0].4), (180.0, 360.0));
    let circles = draw.circles();
    assert!(!circles.is_empty(), "hands on wheel draw circles");
    assert!(circles.iter().all(|(_, r, _)| *r > 0.0));
    // 2 star eyes * (3 halo + 1 body) = 8 strips plus 1 wheel 12-o'clock stripe.
    assert!(draw.strips().len() >= 9);

    // Heart eyes (Love behavior) also render cleanly.
    step_model(&mut model, &inp, 2.0);
    model.run_behavior(Behavior::Love);
    let mut draw_heart = Recorder::default();
    paint_face(&model, VIEW, Some(42), &mut draw_heart).unwrap();
    assert!(draw_heart.strips().len() >= 8);
}

#[test]
fn asleep_props_and_particles_render_expected_primitives() {
    let mut model = settled_idle_model();
    // Force asleep + nightcap + Z particle + all worn props + extra particles.
    model.sleep_stage = 2;
    model.spring_mut(SpringId::Up).v = 1.0;
    model.spring_mut(SpringId::PNightcap).v = 1.0;
    model.spring_mut(SpringId::PPhones).v = 1.0;
    model.spring_mut(SpringId::PBeacon).v = 1.0;
    model.spring_mut(SpringId::PWhistle).v = 1.0;
    model.spring_mut(SpringId::PBuckle).v = 1.0;
    model.spring_mut(SpringId::PShades).v = 1.0;
    model.spring_mut(SpringId::PQuest).v = 1.0;
    model.spring_mut(SpringId::PBulb).v = 1.0;
    model.spring_mut(SpringId::Blush).v = 0.8;
    model.spring_mut(SpringId::MO).v = 0.7;
    model.effort = 0.75;
    model.effort_side = 1;
    model.clock = 0.1; // sin(clock * 9) > 0 so whistle sound lines draw

    for kind in [
        ParticleKind::Spark,
        ParticleKind::Sweat,
        ParticleKind::Z,
        ParticleKind::Chev,
        ParticleKind::Note,
        ParticleKind::Heart,
        ParticleKind::Streak,
        ParticleKind::Bang,
        ParticleKind::Puff,
        ParticleKind::Beep,
        ParticleKind::Wind,
        ParticleKind::Skid,
    ] {
        let mut p = Particle::new(kind, 10.0, -20.0);
        p.life = 2.0;
        p.age = 0.5;
        p.size = 12.0;
        model.spawn(p);
    }

    let mut draw = Recorder::default();
    paint_face(&model, VIEW, Some(42), &mut draw).unwrap();

    let texts = draw.texts();
    assert!(texts.iter().any(|(t, _, _, _)| t == "?"));
    assert!(texts.iter().any(|(t, _, _, _)| t == "Z"));
    assert!(!draw.images().is_empty(), "blush/bulb/phones/beacon use glow texture");
    let lines = draw.lines();
    assert!(!lines.is_empty(), "strokes/shades/wind/streaks draw lines");
    assert!(lines.iter().all(|(_, _, thick, _)| *thick > 0.0));
    assert!(!draw.circles().is_empty(), "joints/whistle/buckle/puffs draw circles");
    assert!(!draw.strips().is_empty(), "ribbons/polygons/beeps draw strips");
}

#[test]
fn set_speed_odometer_hides_eyes_scissors_digits_and_restores_clip() {
    let mut model = settled_idle_model();
    let mut sp = Particle::new(ParticleKind::Speed, 0.0, 0.0);
    sp.life = 2.4;
    sp.age = 0.4; // past SPEED_SHUT_S (0.18), well before shrink-out -> shut_for_speed == 1.0
    sp.delay = 0.0;
    sp.value = 105.0;
    sp.prev = 95.0;
    sp.direction = 1;
    sp.since = 0.0;
    model.spawn(sp);

    let mut draw = Recorder::default();
    paint_face(&model, VIEW, Some(42), &mut draw).unwrap();

    // Digits 1, 0, 5 (and rolling prev digits) are drawn.
    let texts: Vec<String> = draw.texts().into_iter().map(|(t, _, _, _)| t).collect();
    assert!(texts.iter().any(|t| t == "1"));
    assert!(texts.iter().any(|t| t == "0"));
    assert!(texts.iter().any(|t| t == "5"));

    // Glow blob behind speed digits was rendered.
    assert_eq!(draw.images().len(), 1);
    assert_eq!(draw.images()[0].0, 42);

    // Scissor entered the odometer window and restored the outer VIEW clip.
    let scissors = draw.scissors();
    assert_eq!(scissors.len(), 2);
    let odo = scissors[0].unwrap();
    assert!(odo.width > 0.0 && odo.height > 0.0 && odo.height < VIEW.height);
    let restored = scissors[1].unwrap();
    assert_eq!(
        (restored.x, restored.y, restored.width, restored.height),
        (0.0, 0.0, 536.0, 240.0)
    );

    // Rising chevrons above digits are drawn as triangle strips (3 chevrons * (strip + 2 caps) = 9 strips).
    assert_eq!(draw.strips().len(), 9);
}

#[test]
fn robot_face_paint_inputs_integrates_phone_music_and_glow_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("navdy-feedback.json");
    fs::write(
        &path,
        r#"{"receivedAt": 500.0, "feedback": {"music": {"playing": true}}}"#,
    )
    .unwrap();

    let mut face = RobotFace::with_parts(
        Some(99),
        FaceModel::new(Rng::from_seed(7)),
        PhoneMusic::with_path(&path),
    );
    let inp = FaceInputs {
        session: 1,
        v_ego: 5.0,
        ..FaceInputs::default()
    };
    let mut draw = Recorder::default();
    // Advance past hello (2.2 s) and phone settle (1.5 s).
    for i in 0..70 {
        draw.ops.clear();
        let now = 500.0 + (i as f64) * 0.05;
        face.paint_inputs(0.05, now, true, &[], inp.clone(), VIEW, &mut draw)
            .unwrap();
    }
    assert!(face.model().music_on);
    assert_eq!(face.model().mood, Mood::Vibe);
    assert!(face.model_mut().beats > 0);
    assert!(!draw.ops.is_empty());

    // Glow texture buffer has expected size and radial alpha falloff.
    let buf = glow_rgba_128();
    let size = GLOW_TEX_SIZE as usize;
    assert_eq!(buf.len(), size * size * 4);
    let center_a = buf[(size / 2 * size + size / 2) * 4 + 3];
    let corner_a = buf[3];
    assert_eq!(center_a, 255);
    assert_eq!(corner_a, 0);
}
