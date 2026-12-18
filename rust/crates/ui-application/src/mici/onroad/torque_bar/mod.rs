pub mod geometry;
use crate::{
    context::Context,
    onroad::model_renderer::{hsv, math},
    paint::color,
    state::{messages, Status},
};
use geometry::{Arc, ArcCache};
use openpilot_ui_framework::{
    animation::Filter,
    draw::{Draw, PolygonPaint},
    geometry::Point,
    polygon,
    text_layout::float,
    widget::{Frame, RenderResult, Widget, WidgetState},
    Error,
};
use std::cell::RefCell;
thread_local! {
    static ARCS: RefCell<ArcCache> = RefCell::default();
}
pub struct TorqueBar {
    state: WidgetState,
    context: Context,
    demo: bool,
    /// Steering is active even with control disengaged (`lateral_active`):
    /// ssikssik can steer with ACC disabled.
    pub lateral_active: bool,
    torque: Filter,
    opacity: Filter,
}
impl TorqueBar {
    pub fn new(context: Context, fps: f64, demo: bool) -> Self {
        Self {
            state: WidgetState::default(),
            context,
            demo,
            lateral_active: false,
            torque: Filter::new(0.0, 0.1, fps),
            opacity: Filter::new(0.0, 0.1, fps),
        }
    }
    pub fn update_filter(&mut self, value: f64) {
        self.torque.update(value);
    }
    pub fn value(&self) -> f64 {
        self.torque.x
    }
    pub fn opacity(&self) -> f64 {
        self.opacity.x
    }
    /// Hide at once: the torque and opacity filters restart from zero.
    pub fn clear(&mut self) {
        self.torque.x = 0.0;
        self.opacity.x = 0.0;
    }
}
impl Widget for TorqueBar {
    fn state(&self) -> &WidgetState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }
    fn update(&mut self, _: &Frame<'_>, _: &mut dyn Draw) -> Result<(), Error> {
        if self.demo {
            return Ok(());
        }
        let messages = self.context.messages.borrow();
        let controls = messages::controls_state(&messages.state)?;
        let value =
            if matches!(
            controls.get_lateral_control_state().which().map_err(crate::Error::from)?,
            openpilot_cereal::log_capnp::controls_state::lateral_control_state::Which::AngleState(_)
        ) {
                let car = messages::car_state(&messages.state)?;
                let speed = f64::from(car.get_v_ego());
                let actual = f64::from(controls.get_curvature()) * speed.powi(2);
                let desired = f64::from(controls.get_desired_curvature()) * speed.powi(2);
                let difference = desired - actual;
                let compensation =
                    f64::from(messages::live_parameters(&messages.state)?.get_roll())
                        * 9.81
                        * math::interp(speed, &[5.0, 15.0], &[0.0, 1.0])?;
                let lateral = actual - compensation;
                let max = self
                    .context
                    .ui
                    .borrow()
                    .slow
                    .car
                    .map_or(3.0, |car| car.max_lateral_accel);
                if messages::car_control(&messages.state)?.get_lat_active() {
                    math::clip((lateral + difference) / max, -1.0, 1.0)
                } else {
                    0.0
                }
            } else {
                -f64::from(
                    messages::car_output(&messages.state)?
                        .get_actuators_output()
                        .map_err(crate::Error::from)?
                        .get_torque(),
                )
            };
        self.torque.update(value);
        Ok(())
    }
    fn paint(&mut self, _: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
        let status = self.context.ui.borrow().status;
        self.opacity.update(f64::from(
            self.demo || status != Status::Disengaged || self.lateral_active,
        ));
        let alpha = self.opacity.x;
        if alpha <= 1e-3 {
            return Ok(RenderResult::None);
        }
        let torque = self.torque.x;
        let absolute = torque.abs();
        let offset = math::interp(absolute, &[0.5, 1.0], &[22.0, 26.0])?;
        let height = math::interp(absolute, &[0.5, 1.0], &[14.0, 56.0])?;
        let engaged = self.demo || status == Status::Engaged;
        let background_alpha = if engaged || self.lateral_active {
            math::interp(absolute, &[0.5, 1.0], &[0.25, 0.5])?
        } else {
            0.15
        };
        let background = color(255, 255, 255, math::byte(255.0 * background_alpha * alpha)?);
        let rect = self.state.rect;
        let cx = f64::from(rect.x) + f64::from(rect.width) / 2.0 + 8.0;
        let cy = f64::from(rect.y) + f64::from(rect.height) + 1200.0 - offset;
        let span = alpha * 12.7;
        let arc = Arc {
            cx,
            cy,
            radius: 1200.0 + height / 2.0,
            thickness: height,
            start: -90.0 - span / 2.0,
            end: -90.0 + span / 2.0,
        };
        let background_points = ARCS.with(|cache| cache.borrow_mut().points(arc))?;
        polygon::polygon(
            draw,
            &background_points,
            (rect, polygon::Fill::Color(background)),
        )?;
        let a0s = -90.0;
        let a1s = a0s + span / 2.0 * torque;
        if (a1s - a0s).abs() >= 1e-3 {
            let points = ARCS.with(|cache| {
                cache.borrow_mut().points(Arc {
                    start: a0s,
                    end: a1s,
                    ..arc
                })
            })?;
            let edge = background_points
                .iter()
                .map(|point| point.x)
                .reduce(|a, b| {
                    if (torque < 0.0 && b < a) || (torque >= 0.0 && b > a) {
                        b
                    } else {
                        a
                    }
                })
                .ok_or(Error::Contract("empty torque arc"))?;
            let end_normalized = (float(cx * (1.0 - 0.65)) + edge * 0.65) / rect.width;
            let end_x = rect.x + end_normalized * rect.width;
            let start_x =
                float(f64::from(rect.x) + cx / f64::from(rect.width) * f64::from(rect.width));
            let fade = (absolute - 0.75).max(0.0) * 4.0;
            let white = color(255, 255, 255, math::byte(255.0 * 0.9 * alpha)?);
            let yellow = color(255, 200, 0, math::byte(255.0 * alpha)?);
            let orange = color(255, 115, 0, math::byte(255.0 * alpha)?);
            let colors = if engaged {
                [
                    hsv::blend(white, yellow, fade)?,
                    hsv::blend(white, orange, fade)?,
                ]
            } else {
                [color(255, 255, 255, math::byte(255.0 * 0.35 * alpha)?); 2]
            };
            draw.shaded_strip(
                &polygon::triangulate(&points),
                PolygonPaint::Gradient {
                    start: Point {
                        x: start_x,
                        y: rect.y,
                    },
                    end: Point {
                        x: end_x,
                        y: rect.y,
                    },
                    colors: &colors,
                    stops: &[0.0, 1.0],
                },
            )?;
        }
        if absolute < 0.5 {
            draw.circle(
                Point {
                    x: float(cx.trunc()),
                    y: float(
                        (f64::from(rect.y) + f64::from(rect.height) - offset - height / 2.0)
                            .trunc(),
                    ),
                },
                5.0,
                color(182, 182, 182, math::byte(255.0 * 0.9 * alpha)?),
            )?;
        }
        Ok(RenderResult::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::{Actions, PrimeStatus, Translations},
        device::{Config as DeviceConfig, Device},
        params::store::Store,
        state::{ModelStatus, UiState},
    };
    use openpilot_messaging::runtime::SubMaster;
    use openpilot_ui_framework::{
        draw::TextDraw,
        geometry::{MouseEvent, Rect},
        keys::KeyboardInput,
        multilang::Multilang,
        text::{Font, Measure},
        widget::NavigationQueue,
    };
    use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};
    use tempfile::tempdir;

    #[derive(Default)]
    struct CountingDraw {
        draws: usize,
    }
    impl Measure for CountingDraw {
        fn measure(&self, _: Font, _: &str, size: f32, _: f32) -> Point {
            Point { x: size, y: size }
        }
    }
    impl Draw for CountingDraw {
        fn text(&mut self, _: TextDraw<'_>) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
        fn rounded(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
        fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
        fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
        fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
            Ok(())
        }
        fn triangle_strip(&mut self, _: &[Point], _: u32) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
        fn shaded_strip(&mut self, _: &[Point], _: PolygonPaint<'_>) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
        fn circle(&mut self, _: Point, _: f32, _: u32) -> Result<(), Error> {
            self.draws += 1;
            Ok(())
        }
    }

    fn test_context(tmp: &tempfile::TempDir) -> Context {
        let params = Rc::new(Store::new(
            openpilot_params::Params::open(tmp.path(), "params").unwrap(),
        ));
        let memory = Rc::new(Store::new(
            openpilot_params::Params::open(tmp.path(), "memory").unwrap(),
        ));
        let translations_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../openpilot/selfdrive/ui/translations");
        Context {
            ui: Rc::new(RefCell::new(
                UiState::new(params.as_ref(), 0.0, ModelStatus::default()).unwrap(),
            )),
            messages: Rc::new(RefCell::new(
                SubMaster::detached(&messages::services(false), Default::default()).unwrap(),
            )),
            device: Rc::new(RefCell::new(Device::new(DeviceConfig {
                big: false,
                pc: false,
                mici: true,
                target_fps: 60,
            }))),
            params,
            memory,
            translations: Translations::new(
                Multilang::new(&translations_root, Some("en")).unwrap(),
            ),
            prime: Arc::new(PrimeStatus::default()),
            api: crate::services::Api::new(
                "http://127.0.0.1:1".into(),
                tmp.path().into(),
                tmp.path().into(),
            ),
            poll_gate: Arc::default(),
            actions: Actions::default(),
            big: false,
            pc: false,
            device_type: "mici".into(),
            now_monotonic: Rc::new(|| 10.0),
            model_status: Rc::new(|| Ok(ModelStatus::default())),
            now_wall: Rc::new(chrono::Local::now),
            source_root: tmp.path().into(),
            persist_root: tmp.path().into(),
            callbacks: Rc::default(),
        }
    }

    #[test]
    fn early_returns_without_drawing_when_alpha_is_at_or_below_threshold() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut bar = TorqueBar::new(context.clone(), 60.0, false);
        bar.set_rect(Rect {
            x: 0.0,
            y: 0.0,
            width: 536.0,
            height: 240.0,
        });
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();
        let frame = Frame {
            index: 1,
            now: 10.0,
            monotonic: 10.0,
            keyboard: &keyboard,
            navigation: &navigation,
            dt: 1.0 / 60.0,
            target_fps: 60.0,
            awake: true,
            events: &[],
            last_event: MouseEvent::default(),
            cursor: Point::default(),
            wheel: 0.0,
            show_touches: false,
        };
        let mut draw = CountingDraw::default();
        // Disengaged, opacity starts at 0 -> early return with zero draw calls.
        bar.paint(&frame, &mut draw).unwrap();
        assert_eq!(draw.draws, 0);

        // Engaged -> opacity rises above 1e-3 and draws background + dot.
        context.ui.borrow_mut().status = Status::Engaged;
        bar.paint(&frame, &mut draw).unwrap();
        assert!(draw.draws > 0);
    }
}
