//! Wayon DM artwork for NewUi (`mici/onroad/wayon_driver_preview.py` with
//! `mici/onroad/driver_state.py` and `dm_preview.py`).
//!
//! Freshness guards affect presentation only: stale telemetry, frozen model
//! frame IDs, missing faces, or non-finite poses reset the pose/cone/phone
//! artwork and dim the badge rather than showing stale tracking state.
use crate::{
    context::Context,
    paint::{self, color},
    state::messages,
};
use num_traits::ToPrimitive;
use openpilot_cereal::log_capnp::{
    driver_monitoring_state::MonitoringPolicy, selfdrive_state::AlertSize,
};
use openpilot_runtime_core::filters::FirstOrderFilter;
use openpilot_ui_framework::{
    assets::Texture,
    canvas::Canvas,
    draw::Draw,
    geometry::{Point, Rect},
    text_layout::float,
    Error,
};
use std::f64::consts::TAU;

/// Maximum sample / frame-progress age (seconds) considered fresh (`dm_preview.PREVIEW_MAX_AGE`).
pub const PREVIEW_MAX_AGE: f64 = 0.5;
/// Outer badge size (`DriverStateRenderer.BASE_SIZE`).
pub const BASE_SIZE: i32 = 60;
/// Inner person/cone/phone texture size (`round(52 / 60 * 60)`).
pub const ICON_SIZE: i32 = 52;
/// Top-left horizontal offset from the parent road view (`parent.x + 16`).
pub const OFFSET_X: f64 = 16.0;
/// Top-left vertical offset from the parent road view (`parent.y + 10`).
pub const OFFSET_Y: f64 = 10.0;

const AWARENESS_UNFULL_PERCENT: i8 = 95;
const LOOKING_CENTER_THRESHOLD_UPPER_DEG: f64 = 6.0;
const LOOKING_CENTER_THRESHOLD_LOWER_DEG: f64 = 3.0;
const PITCH_BIAS_DEG: f64 = 6.0;
const CONE_COLOR_GREEN: (f64, f64, f64) = (0.0, 255.0, 64.0);
const CONE_COLOR_ORANGE: (f64, f64, f64) = (255.0, 115.0, 0.0);
const PHONE_RING_PERIOD_SECONDS: f64 = 0.9;
const PHONE_PULSE_PERIOD_SECONDS: f64 = 1.4;
const PHONE_RING_DEGREES: f64 = 4.0;

/// `dm_preview.sample_fresh`: positive timestamp within `[0, PREVIEW_MAX_AGE)`.
pub fn sample_fresh(now: f64, timestamp: f64) -> bool {
    timestamp > 0.0 && (0.0..PREVIEW_MAX_AGE).contains(&(now - timestamp))
}

/// Top-left 60x60 Wayon DM artwork rectangle inside `parent`.
pub fn preview_rect(parent: Rect) -> Rect {
    Rect {
        x: float(f64::from(parent.x) + OFFSET_X),
        y: float(f64::from(parent.y) + OFFSET_Y),
        width: float(f64::from(BASE_SIZE)),
        height: float(f64::from(BASE_SIZE)),
    }
}

/// Texture set loaded from `icons_mici/onroad/driver_monitoring/`.
#[derive(Clone, Copy, Debug)]
pub struct Icons {
    pub person: Texture,
    pub cone: Texture,
    pub background: Texture,
    pub phone: Texture,
}

/// One frame's inputs extracted from `UiState` and `SubMaster`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Inputs {
    pub started: bool,
    pub started_frame: i64,
    pub selfdrive_enabled: bool,
    pub always_on_dm: bool,
    pub alert_size_none: bool,
    pub dm2_disabled: bool,
    pub dm_valid: bool,
    pub dm_alive: bool,
    pub dm_recv_frame: i64,
    pub dm_log_mono_time: u64,
    pub dm_all_checks: bool,
    pub ds_valid: bool,
    pub ds_alive: bool,
    pub ds_recv_frame: i64,
    pub ds_log_mono_time: u64,
    pub model_frame_id: u32,
    pub camera_unavailable: bool,
    pub vision_policy_active: bool,
    pub is_rhd: bool,
    pub face_detected: bool,
    pub awareness_percent: i8,
    pub is_distracted: bool,
    pub phone_distracted: bool,
    pub lockout: bool,
    pub always_on_lockout: bool,
    pub pose_pitch: f64,
    pub pose_yaw: f64,
}

fn trunc_byte(value: f64) -> u8 {
    value.trunc().clamp(0.0, 255.0).to_u8().unwrap_or(0)
}

fn round_byte(value: f64) -> u8 {
    value
        .round_ties_even()
        .clamp(0.0, 255.0)
        .to_u8()
        .unwrap_or(0)
}

pub(crate) fn cone_color(green_amount: f64, fade: f64) -> u32 {
    let r = round_byte(
        CONE_COLOR_GREEN.0 * green_amount + CONE_COLOR_ORANGE.0 * (1.0 - green_amount),
    );
    let g = round_byte(
        CONE_COLOR_GREEN.1 * green_amount + CONE_COLOR_ORANGE.1 * (1.0 - green_amount),
    );
    let b = round_byte(
        CONE_COLOR_GREEN.2 * green_amount + CONE_COLOR_ORANGE.2 * (1.0 - green_amount),
    );
    color(r, g, b, trunc_byte(255.0 * fade))
}

pub(crate) struct PreviewCore {
    icons: Icons,
    dt: f64,
    closed: bool,
    started_frame: i64,
    model_frame: Option<u32>,
    model_progress: f64,
    last_draw: f64,
    should_draw: bool,
    is_active: bool,
    is_rhd: bool,
    phone_detected: bool,
    looking_center: bool,
    awareness_unfull: bool,
    fade_filter: FirstOrderFilter,
    color_fade_filter: FirstOrderFilter,
    phone_icon_filter: FirstOrderFilter,
    pitch_filter: FirstOrderFilter,
    yaw_filter: FirstOrderFilter,
    rotation_filter: FirstOrderFilter,
    looking_center_filter: FirstOrderFilter,
}

impl PreviewCore {
    pub(crate) fn new(icons: Icons, fps: f64, started_frame: i64) -> Self {
        let dt = 1.0 / fps;
        Self {
            icons,
            dt,
            closed: false,
            started_frame,
            model_frame: None,
            model_progress: 0.0,
            last_draw: 0.0,
            should_draw: false,
            is_active: false,
            is_rhd: false,
            phone_detected: false,
            looking_center: false,
            awareness_unfull: false,
            fade_filter: FirstOrderFilter::new(0.0, 0.05, dt, true),
            color_fade_filter: FirstOrderFilter::new(1.0, 0.05, dt, true),
            phone_icon_filter: FirstOrderFilter::new(0.0, 0.08, dt, true),
            pitch_filter: FirstOrderFilter::new(0.0, 0.05, dt, false),
            yaw_filter: FirstOrderFilter::new(0.0, 0.05, dt, false),
            rotation_filter: FirstOrderFilter::new(0.0, 0.1, dt, false),
            looking_center_filter: FirstOrderFilter::new(0.0, 0.1, dt, true),
        }
    }

    pub(crate) fn reset_pose(&mut self) {
        self.is_active = false;
        self.phone_detected = false;
        self.looking_center = false;
        self.phone_icon_filter = FirstOrderFilter::new(0.0, 0.08, self.dt, true);
        self.looking_center_filter = FirstOrderFilter::new(0.0, 0.1, self.dt, true);
        self.pitch_filter = FirstOrderFilter::new(0.0, 0.05, self.dt, false);
        self.yaw_filter = FirstOrderFilter::new(0.0, 0.05, self.dt, false);
        self.rotation_filter = FirstOrderFilter::new(0.0, 0.1, self.dt, false);
    }

    pub(crate) fn reset(&mut self) {
        self.reset_pose();
        self.fade_filter = FirstOrderFilter::new(0.0, 0.05, self.dt, true);
        self.color_fade_filter = FirstOrderFilter::new(1.0, 0.05, self.dt, true);
        self.model_frame = None;
        self.model_progress = 0.0;
        self.last_draw = 0.0;
        self.should_draw = false;
    }

    pub(crate) fn close(&mut self) {
        self.closed = true;
        self.reset();
    }

    pub(crate) fn draw_onroad(
        &mut self,
        parent: Rect,
        alert_visible: bool,
        now: f64,
        inputs: Inputs,
        draw: &mut dyn Draw,
    ) -> Result<bool, Error> {
        if self.started_frame != inputs.started_frame {
            self.reset();
            self.started_frame = inputs.started_frame;
        }
        let visible = !self.closed
            && inputs.started
            && (inputs.selfdrive_enabled || inputs.always_on_dm)
            && !alert_visible
            && inputs.alert_size_none
            && !inputs.dm2_disabled;
        if !visible {
            self.reset();
            return Ok(false);
        }
        if now - self.last_draw >= PREVIEW_MAX_AGE {
            self.reset_pose();
        }
        self.last_draw = now;
        self.should_draw = true;
        self.update_state(now, &inputs);
        self.paint(preview_rect(parent), now, draw)?;
        Ok(true)
    }

    fn update_state(&mut self, now: f64, inputs: &Inputs) {
        let topic_fresh = |valid: bool, alive: bool, recv_frame: i64, log_mono_time: u64| {
            valid
                && alive
                && recv_frame > inputs.started_frame
                && sample_fresh(now, log_mono_time.to_f64().unwrap_or(0.0) * 1e-9)
        };
        let mut fresh = topic_fresh(
            inputs.dm_valid,
            inputs.dm_alive,
            inputs.dm_recv_frame,
            inputs.dm_log_mono_time,
        ) && topic_fresh(
            inputs.ds_valid,
            inputs.ds_alive,
            inputs.ds_recv_frame,
            inputs.ds_log_mono_time,
        );
        if fresh && self.model_frame != Some(inputs.model_frame_id) {
            self.model_frame = Some(inputs.model_frame_id);
            self.model_progress = now;
        }
        fresh = fresh && now - self.model_progress < PREVIEW_MAX_AGE;

        if !fresh
            || inputs.camera_unavailable
            || !inputs.face_detected
            || !inputs.pose_pitch.is_finite()
            || !inputs.pose_yaw.is_finite()
        {
            // No stale green cone, phone or retained pose after data/face loss.
            self.reset_pose();
            self.fade_filter.update(0.35);
            return;
        }

        self.is_active = inputs.vision_policy_active;
        self.is_rhd = inputs.is_rhd;
        self.phone_detected = inputs.phone_distracted && inputs.dm_all_checks;
        self.awareness_unfull =
            self.is_active && inputs.awareness_percent < AWARENESS_UNFULL_PERCENT;
        // Calib or DM pose bias + undo sign flip in face_orientation_from_model.
        let face_pitch = inputs.pose_pitch + PITCH_BIAS_DEG.to_radians();
        let face_yaw = -inputs.pose_yaw;

        let should_draw = self.should_draw
            && inputs.alert_size_none
            && (!inputs.started || !inputs.dm2_disabled)
            && inputs.ds_recv_frame > inputs.started_frame;

        self.phone_icon_filter
            .update(if self.phone_detected && should_draw {
                1.0
            } else {
                0.0
            });
        let pitch = self.pitch_filter.update(face_pitch);
        let yaw = self.yaw_filter.update(face_yaw);

        // Hysteresis on looking center
        if pitch.abs() < LOOKING_CENTER_THRESHOLD_LOWER_DEG.to_radians()
            && yaw.abs() < LOOKING_CENTER_THRESHOLD_LOWER_DEG.to_radians()
        {
            self.looking_center = true;
        } else if pitch.abs() > LOOKING_CENTER_THRESHOLD_UPPER_DEG.to_radians()
            || yaw.abs() > LOOKING_CENTER_THRESHOLD_UPPER_DEG.to_radians()
        {
            self.looking_center = false;
        }
        self.looking_center_filter
            .update(if self.looking_center { 1.0 } else { 0.0 });

        // Filter head rotation, handling wrap-around
        let rotation = (pitch * 2.0).atan2(yaw).to_degrees();
        let current = self.rotation_filter.value();
        let angle_diff = (rotation - current + 180.0).rem_euclid(360.0) - 180.0;
        self.rotation_filter.update(current + angle_diff);

        if !should_draw {
            self.fade_filter.update(0.0);
        } else if !self.is_active {
            self.fade_filter.update(0.35);
        } else {
            self.fade_filter.update(1.0);
        }

        self.awareness_unfull |=
            inputs.is_distracted || inputs.lockout || inputs.always_on_lockout;
    }

    fn paint(&mut self, rect: Rect, now: f64, draw: &mut dyn Draw) -> Result<(), Error> {
        let fade = self.fade_filter.value();
        paint::image(
            draw,
            paint::Image {
                texture: self.icons.background,
                rect: Rect {
                    x: rect.x,
                    y: rect.y,
                    width: self.icons.background.width,
                    height: self.icons.background.height,
                },
                origin: Point::default(),
                rotation: 0.0,
                tint: color(255, 255, 255, trunc_byte(255.0 * fade)),
            },
        )?;

        let phone_amount = self.phone_icon_filter.value();
        let person_alpha = trunc_byte(255.0 * 0.9 * fade * (1.0 - phone_amount));
        if person_alpha > 1 {
            paint::image(
                draw,
                paint::Image {
                    texture: self.icons.person,
                    rect: Rect {
                        x: float(
                            f64::from(rect.x)
                                + f64::from(rect.width - self.icons.person.width) / 2.0,
                        ),
                        y: float(
                            f64::from(rect.y)
                                + f64::from(rect.height - self.icons.person.height) / 2.0,
                        ),
                        width: self.icons.person.width,
                        height: self.icons.person.height,
                    },
                    origin: Point::default(),
                    rotation: 0.0,
                    tint: color(255, 255, 255, person_alpha),
                },
            )?;
        }

        if phone_amount > 0.01 {
            let pulse = 1.0
                + 0.035 * (TAU * now / PHONE_PULSE_PERIOD_SECONDS).sin() * phone_amount;
            let rotation =
                (TAU * now / PHONE_RING_PERIOD_SECONDS).sin() * PHONE_RING_DEGREES * phone_amount;
            let width = float(f64::from(self.icons.phone.width) * pulse);
            let height = float(f64::from(self.icons.phone.height) * pulse);
            paint::image(
                draw,
                paint::Image {
                    texture: self.icons.phone,
                    rect: Rect {
                        x: float(f64::from(rect.x) + f64::from(rect.width) / 2.0),
                        y: float(f64::from(rect.y) + f64::from(rect.height) / 2.0),
                        width,
                        height,
                    },
                    origin: Point {
                        x: width / 2.0,
                        y: height / 2.0,
                    },
                    rotation: float(rotation),
                    tint: color(255, 255, 255, trunc_byte(255.0 * 0.92 * fade * phone_amount)),
                },
            )?;
        }

        let green_amount = self
            .color_fade_filter
            .update(if self.awareness_unfull { 0.0 } else { 1.0 });
        if self.is_active {
            paint::image(
                draw,
                paint::Image {
                    texture: self.icons.cone,
                    rect: Rect {
                        x: float(f64::from(rect.x) + f64::from(rect.width) / 2.0),
                        y: float(f64::from(rect.y) + f64::from(rect.height) / 2.0),
                        width: self.icons.cone.width,
                        height: self.icons.cone.height,
                    },
                    origin: Point {
                        x: self.icons.cone.width / 2.0,
                        y: self.icons.cone.height / 2.0,
                    },
                    rotation: float(self.rotation_filter.value() - 90.0),
                    tint: cone_color(green_amount, fade),
                },
            )?;
        }

        Ok(())
    }
}

/// Onroad C4 Wayon driver-monitoring artwork widget.
pub struct WayonDriverPreview {
    context: Context,
    core: PreviewCore,
}

impl WayonDriverPreview {
    /// Loads the 4 DM textures from `icons_mici/onroad/driver_monitoring/`.
    pub fn new(context: Context, canvas: &mut Canvas, fps: f64) -> Result<Self, Error> {
        let icons = Icons {
            person: paint::texture(
                canvas,
                "icons_mici/onroad/driver_monitoring/dm_person.png",
                (ICON_SIZE, ICON_SIZE),
            )?,
            cone: paint::texture(
                canvas,
                "icons_mici/onroad/driver_monitoring/dm_cone.png",
                (ICON_SIZE, ICON_SIZE),
            )?,
            background: paint::texture(
                canvas,
                "icons_mici/onroad/driver_monitoring/dm_background.png",
                (BASE_SIZE, BASE_SIZE),
            )?,
            phone: paint::texture(
                canvas,
                "icons_mici/onroad/driver_monitoring/phone.png",
                (ICON_SIZE, ICON_SIZE),
            )?,
        };
        let started_frame = context.ui.borrow().started_frame;
        Ok(Self {
            context,
            core: PreviewCore::new(icons, fps, started_frame),
        })
    }

    pub fn reset(&mut self) {
        self.core.reset();
    }

    pub fn close(&mut self) {
        self.core.close();
    }

    pub fn is_rhd(&self) -> bool {
        self.core.is_rhd
    }

    pub fn is_active(&self) -> bool {
        self.core.is_active
    }

    pub fn looking_center(&self) -> bool {
        self.core.looking_center
    }

    /// Evaluates visibility and freshness guards, updates DM filters, and draws
    /// the top-left 60x60 artwork when visible.
    pub fn draw_onroad(
        &mut self,
        parent: Rect,
        alert_visible: bool,
        now: f64,
        draw: &mut dyn Draw,
    ) -> Result<bool, crate::Error> {
        let inputs = {
            let ui = self.context.ui.borrow();
            let messages = self.context.messages.borrow();
            let sm = &messages.state;
            let ss = messages::selfdrive_state(sm)?;
            let dm = messages::driver_monitoring_state(sm)?;
            let vision = dm.get_vision_policy_state()?;
            let pose = vision.get_pose()?;
            let ds = messages::driver_state(sm)?;
            let dm_topic = sm.topic("driverMonitoringState")?;
            let ds_topic = sm.topic("driverStateV2")?;
            Inputs {
                started: ui.started,
                started_frame: ui.started_frame,
                selfdrive_enabled: ss.get_enabled(),
                always_on_dm: ui.realtime.value.always_on_dm,
                alert_size_none: ss.get_alert_size()? == AlertSize::None,
                dm2_disabled: dm.get_dm2_disabled(),
                dm_valid: dm_topic.valid,
                dm_alive: dm_topic.alive,
                dm_recv_frame: dm_topic.receive_frame,
                dm_log_mono_time: dm_topic.log_mono_time,
                dm_all_checks: sm.all_checks(&["driverMonitoringState"])?,
                ds_valid: ds_topic.valid,
                ds_alive: ds_topic.alive,
                ds_recv_frame: ds_topic.receive_frame,
                ds_log_mono_time: ds_topic.log_mono_time,
                model_frame_id: ds.get_frame_id(),
                camera_unavailable: dm.get_camera_unavailable(),
                vision_policy_active: dm.get_active_policy()? == MonitoringPolicy::Vision,
                is_rhd: dm.get_is_r_h_d(),
                face_detected: vision.get_face_detected(),
                awareness_percent: vision.get_awareness_percent(),
                is_distracted: vision.get_is_distracted(),
                phone_distracted: vision.get_distracted_types()?.get_phone(),
                lockout: dm.get_lockout(),
                always_on_lockout: dm.get_always_on_lockout(),
                pose_pitch: f64::from(pose.get_pitch()),
                pose_yaw: f64::from(pose.get_yaw()),
            }
        };
        Ok(self
            .core
            .draw_onroad(parent, alert_visible, now, inputs, draw)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_ui_framework::{
        draw::{ImageDraw, TextDraw},
        text::{Font, Measure},
    };

    const PARENT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 536.0,
        height: 240.0,
    };

    const ID_PERSON: u32 = 1;
    const ID_CONE: u32 = 2;
    const ID_BG: u32 = 3;
    const ID_PHONE: u32 = 4;

    #[derive(Clone, Debug, PartialEq)]
    struct DrawnImage {
        id: u32,
        dest: (f32, f32, f32, f32),
        origin: (f32, f32),
        rotation: f32,
        tint: u32,
    }

    #[derive(Default)]
    struct Recorder {
        images: Vec<DrawnImage>,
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
            unreachable!("WayonDriverPreview draws textures only")
        }
        fn rounded(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            unreachable!("WayonDriverPreview draws textures only")
        }
        fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            unreachable!("WayonDriverPreview draws textures only")
        }
        fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
            unreachable!("WayonDriverPreview uses image() only")
        }
        fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
            unreachable!("road view owns clipping")
        }
        fn image(&mut self, image: ImageDraw) -> Result<(), Error> {
            self.images.push(DrawnImage {
                id: image.id,
                dest: (
                    image.destination.x,
                    image.destination.y,
                    image.destination.width,
                    image.destination.height,
                ),
                origin: (image.origin.x, image.origin.y),
                rotation: image.rotation,
                tint: image.tint,
            });
            Ok(())
        }
    }

    fn test_icons() -> Icons {
        Icons {
            person: Texture {
                id: ID_PERSON,
                width: 52.0,
                height: 52.0,
            },
            cone: Texture {
                id: ID_CONE,
                width: 52.0,
                height: 52.0,
            },
            background: Texture {
                id: ID_BG,
                width: 60.0,
                height: 60.0,
            },
            phone: Texture {
                id: ID_PHONE,
                width: 52.0,
                height: 52.0,
            },
        }
    }

    fn preview() -> PreviewCore {
        PreviewCore::new(test_icons(), 20.0, 10)
    }

    fn fresh_inputs(now: f64, frame_id: u32) -> Inputs {
        let mono_ns = ((now - 0.05) * 1e9) as u64;
        Inputs {
            started: true,
            started_frame: 10,
            selfdrive_enabled: true,
            always_on_dm: false,
            alert_size_none: true,
            dm2_disabled: false,
            dm_valid: true,
            dm_alive: true,
            dm_recv_frame: 11,
            dm_log_mono_time: mono_ns,
            dm_all_checks: true,
            ds_valid: true,
            ds_alive: true,
            ds_recv_frame: 11,
            ds_log_mono_time: mono_ns,
            model_frame_id: frame_id,
            camera_unavailable: false,
            vision_policy_active: true,
            is_rhd: false,
            face_detected: true,
            awareness_percent: 100,
            is_distracted: false,
            phone_distracted: false,
            lockout: false,
            always_on_lockout: false,
            pose_pitch: 0.0,
            pose_yaw: 0.0,
        }
    }

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "actual={actual} != expected={expected}"
        );
    }

    #[test]
    fn sample_fresh_enforces_positive_timestamp_and_half_open_window() {
        assert!(!sample_fresh(10.0, 0.0));
        assert!(!sample_fresh(10.0, -1.0));
        assert!(!sample_fresh(10.0, 10.01));
        assert!(sample_fresh(10.0, 10.0));
        assert!(sample_fresh(10.0, 9.501));
        assert!(!sample_fresh(10.0, 9.5));
        assert!(!sample_fresh(10.0, 9.0));
    }

    #[test]
    fn preview_rect_positions_top_left_at_16_10_with_60x60_size() {
        let r = preview_rect(Rect {
            x: 4.0,
            y: 8.0,
            width: 536.0,
            height: 240.0,
        });
        assert_eq!((r.x, r.y, r.width, r.height), (20.0, 18.0, 60.0, 60.0));
    }

    #[test]
    fn visibility_gates_and_close_reset_state() {
        let mut p = preview();
        let mut draw = Recorder::default();

        // Offroad -> hidden
        let mut inp = fresh_inputs(10.0, 1);
        inp.started = false;
        assert!(!p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());
        assert!(draw.images.is_empty());

        // Disengaged without always_on_dm -> hidden
        let mut inp = fresh_inputs(10.0, 1);
        inp.selfdrive_enabled = false;
        assert!(!p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());

        // Disengaged WITH always_on_dm -> visible
        inp.always_on_dm = true;
        assert!(p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());
        assert!(!draw.images.is_empty());

        // Alert visible -> hidden & resets fade
        draw.images.clear();
        assert!(!p.draw_onroad(PARENT, true, 10.05, inp, &mut draw).unwrap());
        assert_eq!(p.fade_filter.value(), 0.0);

        // Non-none AlertSize -> hidden
        let mut inp2 = fresh_inputs(10.1, 2);
        inp2.alert_size_none = false;
        assert!(!p.draw_onroad(PARENT, false, 10.1, inp2, &mut draw).unwrap());

        // dm2Disabled -> hidden
        let mut inp3 = fresh_inputs(10.15, 3);
        inp3.dm2_disabled = true;
        assert!(!p.draw_onroad(PARENT, false, 10.15, inp3, &mut draw).unwrap());

        // close() permanently hides preview
        p.close();
        assert!(!p
            .draw_onroad(PARENT, false, 10.2, fresh_inputs(10.2, 4), &mut draw)
            .unwrap());
        assert!(draw.images.is_empty());
    }

    #[test]
    fn active_vision_draws_background_person_and_rotated_green_cone() {
        let mut p = preview();
        let mut draw = Recorder::default();
        let mut inp = fresh_inputs(10.0, 1);
        // pitch = 0 rad (+6 deg bias), yaw = -0.2 rad (flipped to +0.2 rad)
        inp.pose_yaw = -0.2;
        assert!(p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());

        assert_eq!(draw.images.len(), 3);
        // 1. Background at (16, 10) 60x60, fade = 0.5 -> alpha 127
        assert_eq!(draw.images[0].id, ID_BG);
        assert_eq!(draw.images[0].dest, (16.0, 10.0, 60.0, 60.0));
        assert_eq!(draw.images[0].origin, (0.0, 0.0));
        assert_eq!(draw.images[0].tint, color(255, 255, 255, 127));

        // 2. Person centered at (16 + 4, 10 + 4) = (20, 14) 52x52, alpha = trunc(255 * 0.9 * 0.5) = 114
        assert_eq!(draw.images[1].id, ID_PERSON);
        assert_eq!(draw.images[1].dest, (20.0, 14.0, 52.0, 52.0));
        assert_eq!(draw.images[1].tint, color(255, 255, 255, 114));

        // 3. Green cone centered at (16 + 30, 10 + 30) = (46, 40) 52x52, origin (26, 26)
        assert_eq!(draw.images[2].id, ID_CONE);
        assert_eq!(draw.images[2].dest, (46.0, 40.0, 52.0, 52.0));
        assert_eq!(draw.images[2].origin, (26.0, 26.0));
        let expected_rot = (6_f64.to_radians() * 2.0).atan2(0.2).to_degrees() - 90.0;
        close(f64::from(draw.images[2].rotation), expected_rot);
        assert_eq!(draw.images[2].tint, color(0, 255, 64, 127));
    }

    #[test]
    fn freshness_guards_stuck_frame_id_and_invalid_pose_dim_without_cone_or_phone() {
        let mut p = preview();
        let mut draw = Recorder::default();

        // Establish active tracking with phone at t=10.0, frame_id=1.
        let mut inp = fresh_inputs(10.0, 1);
        inp.phone_distracted = true;
        assert!(p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());
        assert!(draw.images.iter().any(|img| img.id == ID_CONE));
        assert!(draw.images.iter().any(|img| img.id == ID_PHONE));

        // Keep frame_id stuck at 1 past PREVIEW_MAX_AGE (t = 10.5) -> stale!
        draw.images.clear();
        let mut stuck = fresh_inputs(10.5, 1);
        stuck.phone_distracted = true;
        assert!(p.draw_onroad(PARENT, false, 10.5, stuck, &mut draw).unwrap());
        assert!(!p.is_active);
        assert!(draw.images.iter().all(|img| img.id != ID_CONE && img.id != ID_PHONE));

        // Recover with new frame_id, then test NaN pose, cameraUnavailable, !faceDetected, recv_frame == started_frame.
        for case in 0..5_u32 {
            let recover = fresh_inputs(11.0 + f64::from(case) * 0.2, 10 + case);
            draw.images.clear();
            assert!(p
                .draw_onroad(PARENT, false, 11.0 + f64::from(case) * 0.2, recover, &mut draw)
                .unwrap());
            assert!(p.is_active);

            let t_bad = 11.05 + f64::from(case) * 0.2;
            let mut bad = fresh_inputs(t_bad, 100 + case);
            match case {
                0 => bad.pose_pitch = f64::NAN,
                1 => bad.pose_yaw = f64::INFINITY,
                2 => bad.camera_unavailable = true,
                3 => bad.face_detected = false,
                _ => bad.ds_recv_frame = bad.started_frame, // must be strictly > started_frame
            }
            draw.images.clear();
            assert!(p.draw_onroad(PARENT, false, t_bad, bad, &mut draw).unwrap());
            assert!(!p.is_active, "case {case} must hide cone");
            assert!(
                draw.images.iter().all(|img| img.id != ID_CONE && img.id != ID_PHONE),
                "case {case} must not draw cone or phone"
            );
        }
    }

    #[test]
    fn distracted_unfull_awareness_and_lockout_blend_cone_toward_orange() {
        for (name, mutate) in [
            ("awareness<95", (|i: &mut Inputs| i.awareness_percent = 94) as fn(&mut Inputs)),
            ("distracted", |i: &mut Inputs| i.is_distracted = true),
            ("lockout", |i: &mut Inputs| i.lockout = true),
            ("always_on_lockout", |i: &mut Inputs| i.always_on_lockout = true),
        ] {
            let mut p = preview();
            let mut draw = Recorder::default();
            let mut inp = fresh_inputs(10.0, 1);
            mutate(&mut inp);
            assert!(p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());
            // First frame at 20 Hz (rc=0.05 -> alpha=0.5): green_amount = 0.5 -> RGB (128, 185, 32), alpha 127.
            let cone = draw.images.iter().find(|img| img.id == ID_CONE).expect(name);
            assert_eq!(cone.tint, color(128, 185, 32, 127), "{name}");
        }
    }

    #[test]
    fn phone_detection_requires_all_checks_and_animates_pulse_ring() {
        let mut p = preview();
        let mut draw = Recorder::default();

        // phone_distracted without dm_all_checks -> no phone icon.
        let mut inp = fresh_inputs(10.0, 1);
        inp.phone_distracted = true;
        inp.dm_all_checks = false;
        assert!(p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());
        assert!(draw.images.iter().all(|img| img.id != ID_PHONE));

        // With dm_all_checks = true -> phone icon appears with pulse & ring rotation.
        draw.images.clear();
        let mut inp = fresh_inputs(10.05, 2);
        inp.phone_distracted = true;
        inp.dm_all_checks = true;
        assert!(p.draw_onroad(PARENT, false, 10.05, inp, &mut draw).unwrap());
        let phone = draw.images.iter().find(|img| img.id == ID_PHONE).unwrap();
        let phone_amount = 0.05 / (0.08 + 0.05);
        let expected_pulse =
            1.0 + 0.035 * (TAU * 10.05 / PHONE_PULSE_PERIOD_SECONDS).sin() * phone_amount;
        let expected_rot =
            (TAU * 10.05 / PHONE_RING_PERIOD_SECONDS).sin() * PHONE_RING_DEGREES * phone_amount;
        close(f64::from(phone.dest.2), 52.0 * expected_pulse);
        close(f64::from(phone.rotation), expected_rot);
        assert_eq!(phone.origin, (phone.dest.2 / 2.0, phone.dest.3 / 2.0));
    }

    #[test]
    fn started_frame_change_and_draw_gap_reset_pose_and_rotation_wraps() {
        let mut p = preview();
        let mut draw = Recorder::default();

        // Start near +175 deg, step across +/-180 boundary to -175 deg.
        let mut inp = fresh_inputs(10.0, 1);
        inp.pose_pitch = -5_f64.to_radians(); // +1 deg after +6 deg bias
        inp.pose_yaw = 1.0; // flipped to -1.0 -> atan2(+small, -1) near +178 deg
        assert!(p.draw_onroad(PARENT, false, 10.0, inp, &mut draw).unwrap());
        let rot1 = p.rotation_filter.value();
        assert!(rot1 > 170.0);

        let mut inp2 = fresh_inputs(10.05, 2);
        inp2.pose_pitch = -9_f64.to_radians(); // -3 deg after +6 deg bias -> filtered pitch -1 deg -> atan2(-small, -1) near -178 deg
        inp2.pose_yaw = 1.0;
        assert!(p.draw_onroad(PARENT, false, 10.05, inp2, &mut draw).unwrap());
        // Shortest-path wrap advances past +178 toward +180 instead of jumping across 0!
        assert!(p.rotation_filter.value() > rot1);

        // Looking center hysteresis: pitch = -6 deg (net 0) and yaw = 0 enters looking_center.
        let mut centered = fresh_inputs(10.1, 3);
        centered.pose_pitch = -PITCH_BIAS_DEG.to_radians();
        centered.pose_yaw = 0.0;
        for step in 0..20_u32 {
            let t = 10.1 + f64::from(step) * 0.05;
            centered.dm_log_mono_time = ((t - 0.02) * 1e9) as u64;
            centered.ds_log_mono_time = centered.dm_log_mono_time;
            centered.model_frame_id = 3 + step;
            p.draw_onroad(PARENT, false, t, centered, &mut draw).unwrap();
        }
        assert!(p.looking_center);

        // Draw gap >= PREVIEW_MAX_AGE resets pose filters before updating.
        let mut after_gap = fresh_inputs(12.0, 100);
        after_gap.pose_pitch = 0.0;
        after_gap.pose_yaw = -0.3;
        p.draw_onroad(PARENT, false, 12.0, after_gap, &mut draw).unwrap();
        assert!(!p.looking_center);

        // New drive (started_frame changes) resets fade_filter before the new frame updates it.
        let mut new_drive = fresh_inputs(12.05, 101);
        new_drive.started_frame = 20;
        new_drive.dm_recv_frame = 21;
        new_drive.ds_recv_frame = 21;
        p.draw_onroad(PARENT, false, 12.05, new_drive, &mut draw).unwrap();
        // Reset fade to 0.0, then 1 step toward 1.0 -> 0.5.
        close(p.fade_filter.value(), 0.5);
    }
}
