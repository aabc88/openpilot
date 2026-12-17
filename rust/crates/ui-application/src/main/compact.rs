use super::*;
use crate::{
    mici::{
        layouts::{home::Home, offroad_alerts::OffroadAlerts},
        onroad::debug_plot::DebugPlot,
        settings::layout::Settings,
    },
    onroad::robot_face::{replaces_main_content, RobotFace},
};
use openpilot_ui_framework::{scroller::Scroller, widget::Property};

const B1_BADGE_TOP: f64 = 52.0;
const B1_BADGE_RIGHT_MARGIN: f64 = 24.0;

pub(super) struct Compact {
    pub scroller: Scroller,
    pub settings: WidgetHandle,
    alerts: WidgetHandle,
    pub road: WidgetHandle,
    pub robot_face: RobotFace,
    children: [WidgetHandle; 4],
    previous_onroad: bool,
    previous_standstill: bool,
    onroad_delay: Option<f64>,
    setup: bool,
    show_plot_mode: i32,
    next_onroad_param_check: f64,
    cached_show_plot_mode: i32,
    cached_cluster_hud_connected: bool,
    pub in_plot_mode: bool,
    pub settings_in_stack: bool,
    onboarding_in_stack: bool,
    timeout: Rc<Cell<bool>>,
}
impl Compact {
    pub fn new(
        context: Context,
        canvas: &mut Canvas,
        resources: Resources,
        recording: Rc<Cell<bool>>,
        camera: &str,
        rect: Rect,
    ) -> Result<Self, Error> {
        let mut home = Home::new(context.clone(), canvas)?;
        let c = context.clone();
        home.on_settings = Some(Callback::new(move |()| {
            c.open(Page::Settings(Panel::Device))
        }));
        let c = context.clone();
        home.on_carrot_web = Some(Callback::new(move |()| c.open(Page::CarrotWeb)));
        let alerts = WidgetHandle::new(OffroadAlerts::new(context.clone(), canvas)?);
        let settings =
            WidgetHandle::new(Settings::new(context.clone(), canvas, resources)?.navigation());
        // Like Wayon, road-view taps never navigate to the welcome surface.
        let road = WidgetHandle::new(Road::with_camera(
            context.clone(),
            canvas,
            recording,
            camera,
        )?);
        let mut robot_face = RobotFace::new_compact(context.clone(), canvas)?;
        robot_face.set_rect(rect);
        let children = [
            alerts.clone(),
            WidgetHandle::new(home),
            road.clone(),
            WidgetHandle::new(DebugPlot::new(context.clone(), rect)),
        ];
        let mut scroller = Scroller::new(true, true, !context.pc, 20.0);
        scroller.spacing = 0.0;
        scroller.padding = 0.0;
        scroller.edge_shadows = false;
        scroller.reset_on_show = false;
        for child in &children {
            child.borrow_mut()?.set_rect(rect);
            scroller.add(Box::new(shared::Shared::new(child.clone())?))?;
        }
        settings.borrow_mut()?.set_rect(rect);
        let weak = road.downgrade();
        scroller.scrolling_enabled = Property::Dynamic(Box::new(move || {
            weak.upgrade()
                .and_then(|road| road.get::<Road>().ok().map(|road| !road.is_swiping_left()))
                .unwrap_or(true)
        }));
        let timeout = Rc::new(Cell::new(false));
        let request = timeout.clone();
        context.listen(
            crate::context::Event::InteractiveTimeout,
            Callback::new(move |()| request.set(true)),
        );
        Ok(Self {
            scroller,
            settings,
            alerts,
            road,
            robot_face,
            children,
            previous_onroad: false,
            previous_standstill: false,
            onroad_delay: None,
            setup: false,
            show_plot_mode: 0,
            next_onroad_param_check: 0.0,
            cached_show_plot_mode: 0,
            cached_cluster_hud_connected: false,
            in_plot_mode: false,
            settings_in_stack: false,
            onboarding_in_stack: false,
            timeout,
        })
    }
    pub fn is_robot_face_active(&mut self) -> bool {
        replaces_main_content(
            self.robot_face.is_face_mode(),
            self.settings_in_stack || self.onboarding_in_stack,
        )
    }
    fn scroll(&mut self, mut index: usize) -> Result<(), Error> {
        if index == 2 && self.in_plot_mode {
            // Going back to the road while the plot is on means the plot page.
            index = 3;
        }
        let plot = index == 3;
        if !plot && self.in_plot_mode {
            return Ok(());
        }
        self.in_plot_mode = plot;
        let position = f64::from(
            self.scroller
                .item(index)
                .ok_or(Error::Contract("root scroller item missing"))?
                .state()
                .rect
                .x,
        )
        .trunc();
        self.scroller.scroll_to(position, true, false, false)
    }
    fn pop_to(&self, root: &WidgetHandle, frame: &Frame<'_>, index: usize, instant: bool) {
        let weak = root.downgrade();
        frame.navigation.push(NavigationRequest::PopTo {
            target: root.clone(),
            instant,
            callback: Some(Box::new(move || {
                if let Some(root) = weak.upgrade() {
                    if let Ok(mut main) = root.get_mut::<Main>() {
                        if let Layout::Compact(compact) = &mut main.layout {
                            if let Err(error) = compact.scroll(index) {
                                main.context
                                    .actions
                                    .push(Action::Failure(crate::Error::Ui(error)));
                            }
                        }
                    }
                }
            })),
        });
    }
    fn reset_offroad_state(&mut self) {
        self.in_plot_mode = false;
        self.show_plot_mode = 0;
        self.onroad_delay = None;
    }
    pub fn tick(
        &mut self,
        context: &Context,
        root: &WidgetHandle,
        onboarding: &WidgetHandle,
        stack: &openpilot_ui_framework::stack::NavigationStack,
        frame: &Frame<'_>,
    ) -> Result<(), Error> {
        self.tick_with_road_sync(
            context,
            root,
            onboarding,
            stack,
            frame,
            |road, connected, show_camera_with_cluster| {
                road.get_mut::<Road>()?
                    .set_cluster_hud_connected(connected, show_camera_with_cluster);
                Ok(())
            },
        )
    }
    fn tick_with_road_sync(
        &mut self,
        context: &Context,
        root: &WidgetHandle,
        onboarding: &WidgetHandle,
        stack: &openpilot_ui_framework::stack::NavigationStack,
        frame: &Frame<'_>,
        sync_road: impl FnOnce(&WidgetHandle, bool, bool) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.onboarding_in_stack = stack.contains(onboarding);
        self.settings_in_stack = stack.contains(&self.settings);
        if self.onboarding_in_stack {
            return Ok(());
        }
        let started = context.ui.borrow().started;
        if started != self.previous_onroad {
            self.previous_onroad = started;
            self.next_onroad_param_check = 0.0;
            if started {
                self.onroad_delay = Some(frame.now);
            } else {
                self.reset_offroad_state();
                self.scroll(1)?;
            }
        }
        if self
            .onroad_delay
            .is_some_and(|time| frame.now - time >= 2.5)
        {
            self.pop_to(root, frame, 2, false);
            self.onroad_delay = None;
        }
        if started {
            if frame.monotonic >= self.next_onroad_param_check {
                self.cached_show_plot_mode = context.params.integer("ShowPlotMode")?;
                self.cached_cluster_hud_connected =
                    context.params.boolean("ClusterHudConnected")?;
                self.next_onroad_param_check = frame.monotonic + 0.5;
            }
            let plot = self.cached_show_plot_mode;
            let connected = self.cached_cluster_hud_connected;
            sync_road(
                &self.road,
                connected,
                context.ui.borrow().slow.show_camera_with_cluster,
            )?;
            let effective = if connected { 0 } else { plot };
            if effective != self.show_plot_mode {
                self.show_plot_mode = effective;
                if effective > 0 {
                    self.scroll(3)?;
                } else {
                    self.in_plot_mode = false;
                    self.scroll(2)?;
                }
            }
        } else {
            self.next_onroad_param_check = 0.0;
        }
        let standstill = messages::car_state(&context.messages.borrow().state)?.get_standstill();
        if started && !standstill && self.previous_standstill {
            self.pop_to(root, frame, 2, false);
        }
        self.previous_standstill = standstill;
        self.timeout(context, root, onboarding, stack, frame)?;
        Ok(())
    }
    pub fn timeout(
        &mut self,
        context: &Context,
        root: &WidgetHandle,
        onboarding: &WidgetHandle,
        stack: &openpilot_ui_framework::stack::NavigationStack,
        frame: &Frame<'_>,
    ) -> Result<(), Error> {
        if !self.timeout.replace(false) || stack.contains(onboarding) {
            return Ok(());
        }
        if context.ui.borrow().started {
            if !messages::car_state(&context.messages.borrow().state)?.get_standstill() {
                self.pop_to(root, frame, 2, false);
            }
        } else {
            frame.navigation.push(NavigationRequest::PopTo {
                target: root.clone(),
                instant: true,
                callback: None,
            });
            self.reset_offroad_state();
            self.scroll(1)?;
        }
        Ok(())
    }
    pub fn layout(&mut self, rect: Rect) -> Result<(), Error> {
        for index in 0..self.children.len() {
            let widget = self
                .scroller
                .item_mut(index)
                .ok_or(Error::Contract("root scroller item missing"))?;
            widget.set_rect(Rect {
                width: rect.width,
                height: rect.height,
                ..widget.state().rect
            });
        }
        self.scroller.set_rect(rect);
        self.robot_face.set_rect(rect);
        Ok(())
    }
    pub fn paint(
        &mut self,
        context: &Context,
        state: &WidgetState,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
    ) -> Result<RenderResult, Error> {
        self.paint_with_b1_status(state, frame, draw, || {
            crate::indicator_display::b1_current_status((context.now_monotonic)())
        })
    }
    fn paint_with_b1_status(
        &mut self,
        state: &WidgetState,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
        b1_status: impl FnOnce() -> Option<&'static str>,
    ) -> Result<RenderResult, Error> {
        if !self.setup {
            let alerts = self.alerts.get::<OffroadAlerts>()?.active_alerts();
            self.scroller.scroll_to(
                if alerts > 0 {
                    f64::from(
                        self.scroller
                            .item(0)
                            .ok_or(Error::Contract("root alerts item missing"))?
                            .state()
                            .rect
                            .x,
                    )
                } else {
                    f64::from(state.rect.width)
                },
                false,
                false,
                false,
            )?;
            self.setup = true;
        }
        let result = if self.is_robot_face_active() {
            self.robot_face.set_rect(state.rect);
            self.robot_face.state_mut().enabled = state.enabled.get().into();
            self.robot_face.render(frame, draw)?
        } else {
            self.scroller.state.enabled = state.enabled.get().into();
            self.scroller.render(frame, draw)?
        };
        crate::indicator_display::draw_b1_badge_state(
            draw,
            b1_status(),
            state.rect,
            Some(B1_BADGE_TOP),
            Some(B1_BADGE_RIGHT_MARGIN),
        )?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::{Actions, Event, PrimeStatus, Translations},
        device::{Config as DeviceConfig, Device},
        mici::onroad::robot_face as new_ui_robot_face,
        onroad::robot_face::FaceState,
        paint::color,
        params::store::Store,
        state::{ModelStatus, UiState},
    };
    use openpilot_cereal::log_capnp::event;
    use openpilot_messaging::runtime::SubMaster;
    use openpilot_ui_framework::{
        draw::TextDraw,
        geometry::{MouseEvent, Point},
        keys::KeyboardInput,
        multilang::Multilang,
        stack::NavigationStack,
        text::{Font, Measure},
        widget::NavigationQueue,
    };
    use std::{path::PathBuf, sync::Arc};
    use tempfile::tempdir;

    const COMPACT_RECT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 536.0,
        height: 240.0,
    };
    const SCROLLER_MARKER: u32 = color(12, 34, 56, 255);
    const ALERT_MARKER: u32 = color(200, 40, 40, 255);

    #[derive(Clone, Debug, PartialEq)]
    enum DrawOp {
        Rounded {
            rect: (f32, f32, f32, f32),
            roundness: f32,
            color: u32,
        },
        RoundedSegments,
        Circle {
            center: (f32, f32),
            radius: f32,
            color: u32,
        },
        Line,
        TriangleStrip,
        Text {
            text: String,
            position: (f32, f32),
            size: f32,
            color: u32,
            font: Font,
        },
        Scissor(bool),
    }

    #[derive(Default)]
    struct Recorder {
        ops: Vec<DrawOp>,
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
        fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
            self.ops.push(DrawOp::Text {
                text: text.text.into(),
                position: (text.position.x, text.position.y),
                size: text.size,
                color: text.color,
                font: text.font,
            });
            Ok(())
        }
        fn rounded(&mut self, rect: Rect, roundness: f32, color: u32) -> Result<(), Error> {
            self.ops.push(DrawOp::Rounded {
                rect: (rect.x, rect.y, rect.width, rect.height),
                roundness,
                color,
            });
            Ok(())
        }
        fn rounded_segments(
            &mut self,
            _: Rect,
            _: f32,
            _: i32,
            _: u32,
            _: bool,
        ) -> Result<(), Error> {
            self.ops.push(DrawOp::RoundedSegments);
            Ok(())
        }
        fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
            Ok(())
        }
        fn scissor(&mut self, rect: Option<Rect>) -> Result<(), Error> {
            self.ops.push(DrawOp::Scissor(rect.is_some()));
            Ok(())
        }
        fn circle(&mut self, center: Point, radius: f32, color: u32) -> Result<(), Error> {
            self.ops.push(DrawOp::Circle {
                center: (center.x, center.y),
                radius,
                color,
            });
            Ok(())
        }
        fn line(&mut self, _: Point, _: Point, _: f32, _: u32) -> Result<(), Error> {
            self.ops.push(DrawOp::Line);
            Ok(())
        }
        fn triangle_strip(&mut self, _: &[Point], _: u32) -> Result<(), Error> {
            self.ops.push(DrawOp::TriangleStrip);
            Ok(())
        }
    }

    #[derive(Default)]
    struct StubWidget {
        state: WidgetState,
        paints: Rc<Cell<u32>>,
        last_rect: Rc<Cell<Rect>>,
        marker: Option<u32>,
    }
    impl StubWidget {
        fn tracked(
            paints: Rc<Cell<u32>>,
            last_rect: Rc<Cell<Rect>>,
            marker: Option<u32>,
        ) -> Self {
            Self {
                state: WidgetState::default(),
                paints,
                last_rect,
                marker,
            }
        }
    }
    impl Widget for StubWidget {
        fn state(&self) -> &WidgetState {
            &self.state
        }
        fn state_mut(&mut self) -> &mut WidgetState {
            &mut self.state
        }
        fn paint(&mut self, _: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
            self.paints.set(self.paints.get() + 1);
            self.last_rect.set(self.state.rect);
            if let Some(tint) = self.marker {
                draw.rounded(self.state.rect, 0.0, tint)?;
            }
            Ok(RenderResult::None)
        }
    }

    fn test_context(tmp: &tempfile::TempDir) -> Context {
        test_context_with_clock(tmp, Rc::new(Cell::new(10.0)))
    }

    fn test_context_with_clock(tmp: &tempfile::TempDir, clock: Rc<Cell<f64>>) -> Context {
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
                target_fps: 20,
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
            now_monotonic: Rc::new(move || clock.get()),
            model_status: Rc::new(|| Ok(ModelStatus::default())),
            now_wall: Rc::new(chrono::Local::now),
            source_root: tmp.path().into(),
            persist_root: tmp.path().into(),
            callbacks: Rc::default(),
        }
    }

    struct TestCompact {
        compact: Compact,
        child_paints: [Rc<Cell<u32>>; 4],
        alert_paints: Rc<Cell<u32>>,
        alert_rect: Rc<Cell<Rect>>,
    }

    fn test_compact_harness(context: &Context) -> TestCompact {
        let child_paints: [Rc<Cell<u32>>; 4] = std::array::from_fn(|_| Rc::new(Cell::new(0)));
        let children: [WidgetHandle; 4] = std::array::from_fn(|index| {
            let widget = StubWidget::tracked(
                child_paints[index].clone(),
                Rc::new(Cell::new(Rect::default())),
                Some(SCROLLER_MARKER),
            );
            let handle = WidgetHandle::new(widget);
            handle.borrow_mut().unwrap().set_rect(Rect {
                x: (index as f32) * 536.0,
                y: 0.0,
                width: 536.0,
                height: 240.0,
            });
            handle
        });
        let mut scroller = Scroller::new(true, true, true, 20.0);
        scroller.spacing = 0.0;
        scroller.padding = 0.0;
        scroller.edge_shadows = false;
        scroller.reset_on_show = false;
        scroller.set_rect(COMPACT_RECT);
        for child in &children {
            scroller
                .add(Box::new(shared::Shared::new(child.clone()).unwrap()))
                .unwrap();
        }
        let alert_paints = Rc::new(Cell::new(0));
        let alert_rect = Rc::new(Cell::new(Rect::default()));
        let mut robot_face = RobotFace::with_custom_alerts(
            context.clone(),
            Box::new(StubWidget::tracked(
                alert_paints.clone(),
                alert_rect.clone(),
                Some(ALERT_MARKER),
            )),
        );
        robot_face.set_rect(COMPACT_RECT);
        let timeout = Rc::new(Cell::new(false));
        let request = timeout.clone();
        context.listen(
            Event::InteractiveTimeout,
            Callback::new(move |()| request.set(true)),
        );
        TestCompact {
            compact: Compact {
                scroller,
                settings: WidgetHandle::new(StubWidget::default()),
                alerts: children[0].clone(),
                road: children[2].clone(),
                robot_face,
                children,
                previous_onroad: false,
                previous_standstill: false,
                onroad_delay: None,
                setup: true,
                show_plot_mode: 0,
                next_onroad_param_check: 0.0,
                cached_show_plot_mode: 0,
                cached_cluster_hud_connected: false,
                in_plot_mode: false,
                settings_in_stack: false,
                onboarding_in_stack: false,
                timeout,
            },
            child_paints,
            alert_paints,
            alert_rect,
        }
    }

    fn test_compact(context: &Context) -> Compact {
        test_compact_harness(context).compact
    }

    fn root_state() -> WidgetState {
        let mut state = WidgetState::default();
        state.rect = COMPACT_RECT;
        state.enabled = true.into();
        state
    }

    fn frame<'a>(
        now: f64,
        keyboard: &'a KeyboardInput,
        navigation: &'a NavigationQueue,
    ) -> Frame<'a> {
        frame_with_events(now, keyboard, navigation, &[])
    }

    fn frame_with_events<'a>(
        now: f64,
        keyboard: &'a KeyboardInput,
        navigation: &'a NavigationQueue,
        events: &'a [MouseEvent],
    ) -> Frame<'a> {
        Frame {
            index: 0,
            now,
            monotonic: now,
            keyboard,
            navigation,
            dt: 0.05,
            target_fps: 20.0,
            awake: true,
            events,
            last_event: events.last().copied().unwrap_or_default(),
            cursor: Point::default(),
            wheel: 0.0,
            show_touches: false,
        }
    }

    fn push_car_state(context: &Context, now: f64, standstill: bool) {
        let mut message = capnp::message::Builder::new_default();
        let mut ev = message.init_root::<event::Builder<'_>>();
        ev.set_valid(true);
        ev.init_car_state().set_standstill(standstill);
        let bytes = capnp::serialize::write_message_to_words(&message);
        context
            .messages
            .borrow_mut()
            .state
            .update(now, &[bytes])
            .unwrap();
    }

    #[test]
    fn offroad_transition_clears_plot_mode_and_delay_before_scrolling_home() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut compact = test_compact(&context);
        let root = WidgetHandle::new(StubWidget::default());
        let onboarding = WidgetHandle::new(StubWidget::default());
        let stack = NavigationStack::default();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // Enter onroad in plot mode with a pending onroad_delay.
        compact.previous_onroad = true;
        compact.in_plot_mode = true;
        compact.show_plot_mode = 2;
        compact.onroad_delay = Some(10.0);
        assert!(!compact.scroller.auto_scrolling());

        // Transition offroad: must reset plot/delay BEFORE scroll(1) so scroll(1) is not blocked.
        context.ui.borrow_mut().started = false;
        let f = frame(11.0, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(!compact.in_plot_mode);
        assert_eq!(compact.show_plot_mode, 0);
        assert_eq!(compact.onroad_delay, None);
        assert!(compact.scroller.auto_scrolling());
        assert!(navigation.pop().is_none());

        // Later offroad tick after 2.5s must not fire a stale onroad_delay PopTo.
        let f = frame(15.0, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(navigation.pop().is_none());

        // Returning onroad with ShowPlotMode=2 re-enters plot mode because show_plot_mode reset to 0.
        context.params.put_int("ShowPlotMode", 2).unwrap();
        context.ui.borrow_mut().started = true;
        let f = frame(16.0, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(compact.in_plot_mode);
        assert_eq!(compact.show_plot_mode, 2);
        assert_eq!(compact.onroad_delay, Some(16.0));
    }

    #[test]
    fn offroad_interactive_timeout_clears_plot_mode_and_delay_before_scrolling_home() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut compact = test_compact(&context);
        let root = WidgetHandle::new(StubWidget::default());
        let onboarding = WidgetHandle::new(StubWidget::default());
        let stack = NavigationStack::default();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        context.ui.borrow_mut().started = false;
        compact.in_plot_mode = true;
        compact.show_plot_mode = 1;
        compact.onroad_delay = Some(10.0);
        context.event(Event::InteractiveTimeout);
        assert!(!compact.scroller.auto_scrolling());

        let f = frame(20.0, &keyboard, &navigation);
        compact
            .timeout(&context, &root, &onboarding, &stack, &f)
            .unwrap();
        assert!(!compact.in_plot_mode);
        assert_eq!(compact.show_plot_mode, 0);
        assert_eq!(compact.onroad_delay, None);
        assert!(compact.scroller.auto_scrolling());
        assert!(matches!(
            navigation.pop(),
            Some(NavigationRequest::PopTo {
                target,
                instant: true,
                callback: None,
            }) if target.same(&root)
        ));
    }

    #[test]
    fn standstill_exit_only_pops_to_road_while_onroad() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut compact = test_compact(&context);
        let root = WidgetHandle::new(StubWidget::default());
        let onboarding = WidgetHandle::new(StubWidget::default());
        let stack = NavigationStack::default();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // Offroad: standstill true -> false must NOT pop_to road.
        context.ui.borrow_mut().started = false;
        compact.previous_onroad = false;
        push_car_state(&context, 10.0, true);
        let f = frame(10.0, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(compact.previous_standstill);
        assert!(navigation.pop().is_none());

        push_car_state(&context, 10.1, false);
        let f = frame(10.1, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(!compact.previous_standstill);
        assert!(navigation.pop().is_none());

        // Onroad: standstill true -> false MUST pop_to road.
        context.ui.borrow_mut().started = true;
        compact.previous_onroad = true;
        push_car_state(&context, 11.0, true);
        let f = frame(11.0, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(compact.previous_standstill);
        assert!(navigation.pop().is_none());

        push_car_state(&context, 11.1, false);
        let f = frame(11.1, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(!compact.previous_standstill);
        assert!(matches!(
            navigation.pop(),
            Some(NavigationRequest::PopTo {
                target,
                instant: false,
                callback: Some(_),
            }) if target.same(&root)
        ));
    }

    #[test]
    fn robot_face_replaces_scroller_when_enabled_or_in_test_mode_and_restores_when_off() {
        let tmp = tempdir().unwrap();
        let clock = Rc::new(Cell::new(10.0));
        let context = test_context_with_clock(&tmp, clock.clone());
        let mut harness = test_compact_harness(&context);
        let state = root_state();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // Default off: scroller paints, robot face and alerts do not.
        let mut draw = Recorder::default();
        let f = frame(10.0, &keyboard, &navigation);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert!(!harness.compact.is_robot_face_active());
        assert_eq!(harness.child_paints[0].get(), 1);
        assert_eq!(harness.alert_paints.get(), 0);
        assert!(draw.ops.iter().any(|op| matches!(
            op,
            DrawOp::Rounded { color: tint, .. } if *tint == SCROLLER_MARKER
        )));

        // Enable RobotFaceUI offroad: replaces scroller, draws Idle face, suppresses onroad alerts.
        context.params.put_bool("RobotFaceUI", true).unwrap();
        clock.set(11.0);
        let mut draw = Recorder::default();
        let f = frame(11.0, &keyboard, &navigation);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert!(harness.compact.is_robot_face_active());
        assert_eq!(harness.child_paints[0].get(), 1);
        assert_eq!(harness.alert_paints.get(), 0);
        assert_eq!(harness.compact.robot_face.engine.face_state, FaceState::Idle);
        let face_rect = harness.compact.robot_face.state().rect;
        assert_eq!(
            (face_rect.x, face_rect.y, face_rect.width, face_rect.height),
            (
                COMPACT_RECT.x,
                COMPACT_RECT.y,
                COMPACT_RECT.width,
                COMPACT_RECT.height
            )
        );
        assert_eq!(
            draw.ops[0],
            DrawOp::Rounded {
                rect: (0.0, 0.0, 536.0, 240.0),
                roundness: 0.0,
                color: color(0, 0, 0, 255),
            }
        );
        assert!(draw.ops.iter().any(|op| *op == DrawOp::RoundedSegments));

        // Onroad with RobotFaceUI: draws Engaged face AND alerts on top; taps do not trigger scroll_home.
        {
            let mut ui = context.ui.borrow_mut();
            ui.started = true;
            ui.engaged = true;
        }
        clock.set(11.5);
        let tap = [
            MouseEvent {
                pos: Point { x: 200.0, y: 120.0 },
                slot: 0,
                pressed: true,
                released: false,
                down: true,
                time: 11.5,
            },
            MouseEvent {
                pos: Point { x: 200.0, y: 120.0 },
                slot: 0,
                pressed: false,
                released: true,
                down: false,
                time: 11.55,
            },
        ];
        let mut draw = Recorder::default();
        let f = frame_with_events(11.55, &keyboard, &navigation, &tap);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert_eq!(harness.child_paints[0].get(), 1);
        assert_eq!(harness.alert_paints.get(), 1);
        let alert_rect = harness.alert_rect.get();
        assert_eq!(
            (
                alert_rect.x,
                alert_rect.y,
                alert_rect.width,
                alert_rect.height
            ),
            (
                COMPACT_RECT.x,
                COMPACT_RECT.y,
                COMPACT_RECT.width,
                COMPACT_RECT.height
            )
        );
        assert_eq!(
            harness.compact.robot_face.engine.face_state,
            FaceState::Engaged
        );
        assert!(!harness.compact.scroller.auto_scrolling());
        let alert_idx = draw
            .ops
            .iter()
            .position(|op| matches!(op, DrawOp::Rounded { color: tint, .. } if *tint == ALERT_MARKER))
            .expect("alert marker drawn over robot face");
        assert!(alert_idx > 0);

        // Toggle OFF + RobotFaceTest != 0: stays active in test preview mode even offroad.
        context.ui.borrow_mut().started = false;
        context.ui.borrow_mut().engaged = false;
        context.params.put_bool("RobotFaceUI", false).unwrap();
        context
            .params
            .put_int("RobotFaceTest", FaceState::HardBrake as i32)
            .unwrap();
        clock.set(12.2);
        let mut draw = Recorder::default();
        let f = frame(12.2, &keyboard, &navigation);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert!(harness.compact.is_robot_face_active());
        assert_eq!(harness.child_paints[0].get(), 1);
        assert_eq!(harness.alert_paints.get(), 1);
        assert_eq!(
            harness.compact.robot_face.engine.face_state,
            FaceState::HardBrake
        );
        assert!(draw.ops.iter().any(|op| matches!(
            op,
            DrawOp::Text { text, .. } if text == "표정 테스트: 급제동 (10초 후 자동 복귀)"
        )));

        // Clearing RobotFaceTest returns control cleanly to the scroller.
        context.params.put_int("RobotFaceTest", 0).unwrap();
        clock.set(12.8);
        let mut draw = Recorder::default();
        let f = frame(12.8, &keyboard, &navigation);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert!(!harness.compact.is_robot_face_active());
        assert_eq!(harness.child_paints[0].get(), 2);
    }

    #[test]
    fn robot_face_yields_to_settings_and_onboarding_on_navigation_stack() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut harness = test_compact_harness(&context);
        let root = WidgetHandle::new(StubWidget::default());
        let onboarding = WidgetHandle::new(StubWidget::default());
        let mut stack = NavigationStack::default();
        let state = root_state();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        context.params.put_bool("RobotFaceUI", true).unwrap();
        let f = frame(10.0, &keyboard, &navigation);
        stack.push(root.clone(), &f).unwrap();
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(harness.compact.is_robot_face_active());

        // Settings on the nav stack suppresses robot face so the user sees the scroller behind it.
        stack
            .push(harness.compact.settings.clone(), &f)
            .unwrap();
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(!harness.compact.is_robot_face_active());
        let mut draw = Recorder::default();
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert_eq!(harness.child_paints[0].get(), 1);

        // Popping Settings restores RobotFace immediately.
        stack.pop(None, &f).unwrap();
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(harness.compact.is_robot_face_active());
        let mut draw = Recorder::default();
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert_eq!(harness.child_paints[0].get(), 1);

        // Onboarding on the nav stack also suppresses RobotFace even though tick returns early.
        stack.push(onboarding.clone(), &f).unwrap();
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(!harness.compact.is_robot_face_active());
        let mut draw = Recorder::default();
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert_eq!(harness.child_paints[0].get(), 2);

        // Popping Onboarding restores RobotFace.
        stack.pop(None, &f).unwrap();
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(harness.compact.is_robot_face_active());
    }

    #[test]
    fn new_ui_mode_stays_separate_from_robot_face_ui_and_plot_mode_transitions_stay_synced() {
        let tmp = tempdir().unwrap();
        let clock = Rc::new(Cell::new(10.0));
        let context = test_context_with_clock(&tmp, clock.clone());
        let mut harness = test_compact_harness(&context);
        let root = WidgetHandle::new(StubWidget::default());
        let onboarding = WidgetHandle::new(StubWidget::default());
        let stack = NavigationStack::default();
        let state = root_state();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // NewUi == 3 is the onroad-only compact robot face (Road), independent of RobotFaceUI.
        assert!(new_ui_robot_face::replaces_view(true, 3));
        assert!(!new_ui_robot_face::replaces_view(false, 3));
        assert!(!new_ui_robot_face::replaces_view(true, 1));
        assert!(!new_ui_robot_face::replaces_view(true, 2));

        context.params.put_int("NewUi", 3).unwrap();
        context.ui.borrow_mut().started = true;
        assert!(!harness.compact.is_robot_face_active());
        context.ui.borrow_mut().started = false;
        assert!(!harness.compact.is_robot_face_active());

        // While RobotFaceUI is active, ShowPlotMode and offroad reset still stay synchronized.
        context.params.put_bool("RobotFaceUI", true).unwrap();
        context.params.put_int("ShowPlotMode", 2).unwrap();
        context.ui.borrow_mut().started = true;
        clock.set(11.0);
        let f = frame(11.0, &keyboard, &navigation);
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(harness.compact.in_plot_mode);
        assert_eq!(harness.compact.show_plot_mode, 2);
        assert!(harness.compact.is_robot_face_active());
        let mut draw = Recorder::default();
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert_eq!(harness.child_paints[0].get(), 0);

        context.ui.borrow_mut().started = false;
        let f = frame(11.5, &keyboard, &navigation);
        harness
            .compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f, |_, _, _| Ok(()))
            .unwrap();
        assert!(!harness.compact.in_plot_mode);
        assert_eq!(harness.compact.show_plot_mode, 0);
    }

    #[test]
    fn compact_paint_draws_b1_badge_on_top_with_c4_margins_or_omits_when_unenrolled() {
        let tmp = tempdir().unwrap();
        let clock = Rc::new(Cell::new(10.0));
        let context = test_context_with_clock(&tmp, clock.clone());
        let mut harness = test_compact_harness(&context);
        let state = root_state();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // Unenrolled (None) or unknown status draws no B1 badge.
        let mut draw = Recorder::default();
        let f = frame(10.0, &keyboard, &navigation);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert!(!draw
            .ops
            .iter()
            .any(|op| matches!(op, DrawOp::Text { text, .. } if text.starts_with("S3 ·"))));

        // Enrolled ready state in scroller mode draws badge AFTER scroller at top=52, right_margin=24.
        let mut draw = Recorder::default();
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || Some("ready"))
            .unwrap();
        let scroller_idx = draw
            .ops
            .iter()
            .position(|op| matches!(op, DrawOp::Rounded { color: tint, .. } if *tint == SCROLLER_MARKER))
            .expect("scroller painted");
        let pill_idx = draw
            .ops
            .iter()
            .position(|op| {
                *op == DrawOp::Rounded {
                    rect: (384.0, 52.0, 128.0, float(16.0 * 1.55)),
                    roundness: 0.7,
                    color: color(10, 18, 25, 220),
                }
            })
            .expect("B1 badge pill at C4 top=52 right_margin=24");
        assert!(pill_idx > scroller_idx);
        assert_eq!(
            draw.ops[pill_idx + 1],
            DrawOp::Circle {
                center: (float(384.0 + 16.0 * 0.62), float(52.0 + 16.0 * 0.77)),
                radius: float(16.0 * 0.19),
                color: color(96, 232, 162, 255),
            }
        );
        assert_eq!(
            draw.ops[pill_idx + 2],
            DrawOp::Text {
                text: "S3 · CAN 연결".into(),
                position: (float(384.0 + 16.0 * 1.05), float(52.0 + 16.0 * 0.24)),
                size: 16.0,
                color: color(255, 255, 255, 255),
                font: Font::Display,
            }
        );

        // In RobotFaceUI mode onroad, B1 badge still draws ON TOP of robot face and alerts.
        context.params.put_bool("RobotFaceUI", true).unwrap();
        context.ui.borrow_mut().started = true;
        clock.set(11.0);
        let mut draw = Recorder::default();
        let f = frame(11.0, &keyboard, &navigation);
        harness
            .compact
            .paint_with_b1_status(&state, &f, &mut draw, || Some("driver_override"))
            .unwrap();
        assert!(!draw
            .ops
            .iter()
            .any(|op| matches!(op, DrawOp::Rounded { color: tint, .. } if *tint == SCROLLER_MARKER)));
        let alert_idx = draw
            .ops
            .iter()
            .position(|op| matches!(op, DrawOp::Rounded { color: tint, .. } if *tint == ALERT_MARKER))
            .expect("onroad alert painted over robot face");
        let pill_idx = draw
            .ops
            .iter()
            .position(|op| {
                *op == DrawOp::Rounded {
                    rect: (384.0, 52.0, 128.0, float(16.0 * 1.55)),
                    roundness: 0.7,
                    color: color(10, 18, 25, 220),
                }
            })
            .expect("B1 badge pill over robot face");
        assert!(pill_idx > alert_idx);
        assert_eq!(
            draw.ops[pill_idx + 1],
            DrawOp::Circle {
                center: (float(384.0 + 16.0 * 0.62), float(52.0 + 16.0 * 0.77)),
                radius: float(16.0 * 0.19),
                color: color(255, 197, 89, 255),
            }
        );
        assert_eq!(
            draw.ops[pill_idx + 2],
            DrawOp::Text {
                text: "S3 · 레버 우선".into(),
                position: (float(384.0 + 16.0 * 1.05), float(52.0 + 16.0 * 0.24)),
                size: 16.0,
                color: color(255, 255, 255, 255),
                font: Font::Display,
            }
        );
    }

    #[test]
    fn road_tap_never_navigates_to_home_and_plot_scroll_redirects_road_to_plot() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut compact = test_compact(&context);
        let state = root_state();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // Scroll to road page (index 2); tapping road never auto-scrolls back to home.
        compact.scroller.scroll_to(1072.0, false, false, false).unwrap();
        assert!(!compact.scroller.auto_scrolling());
        let tap = [
            MouseEvent {
                pos: Point { x: 200.0, y: 120.0 },
                slot: 0,
                pressed: true,
                released: false,
                down: true,
                time: 10.0,
            },
            MouseEvent {
                pos: Point { x: 200.0, y: 120.0 },
                slot: 0,
                pressed: false,
                released: true,
                down: false,
                time: 10.05,
            },
        ];
        let mut draw = Recorder::default();
        let f = frame_with_events(10.05, &keyboard, &navigation, &tap);
        compact
            .paint_with_b1_status(&state, &f, &mut draw, || None)
            .unwrap();
        assert!(!compact.scroller.auto_scrolling());

        // While in plot mode, scrolling to road (index 2) redirects to plot (index 3)
        // instead of returning early, while scrolling to home (index 1) stays blocked.
        compact.in_plot_mode = true;
        compact.scroll(1).unwrap();
        assert!(!compact.scroller.auto_scrolling());
        assert!(compact.in_plot_mode);
        compact.scroll(2).unwrap();
        assert!(compact.scroller.auto_scrolling());
        assert!(compact.in_plot_mode);
    }

    #[test]
    fn onroad_plot_and_cluster_params_are_throttled_to_half_second() {
        let tmp = tempdir().unwrap();
        let context = test_context(&tmp);
        let mut compact = test_compact(&context);
        let root = WidgetHandle::new(StubWidget::default());
        let onboarding = WidgetHandle::new(StubWidget::default());
        let stack = NavigationStack::default();
        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        context.ui.borrow_mut().started = true;
        compact.previous_onroad = true;
        context.params.put_int("ShowPlotMode", 0).unwrap();
        let f1 = frame(10.0, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f1, |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(compact.show_plot_mode, 0);

        // Within 0.5s window, cached values remain active without re-reading params.
        context.params.put_int("ShowPlotMode", 2).unwrap();
        let f2 = frame(10.4, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f2, |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(compact.show_plot_mode, 0);

        // Once 0.5s elapses, ShowPlotMode refresh takes effect and enters plot mode.
        let f3 = frame(10.5, &keyboard, &navigation);
        compact
            .tick_with_road_sync(&context, &root, &onboarding, &stack, &f3, |_, _, _| Ok(()))
            .unwrap();
        assert_eq!(compact.show_plot_mode, 2);
        assert!(compact.in_plot_mode);
    }
}
