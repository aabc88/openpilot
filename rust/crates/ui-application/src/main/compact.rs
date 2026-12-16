use super::*;
use crate::mici::{
    layouts::{home::Home, offroad_alerts::OffroadAlerts},
    onroad::debug_plot::DebugPlot,
    settings::layout::Settings,
};
use openpilot_ui_framework::{scroller::Scroller, widget::Property};
pub(super) struct Compact {
    pub scroller: Scroller,
    pub settings: WidgetHandle,
    alerts: WidgetHandle,
    pub road: WidgetHandle,
    children: [WidgetHandle; 4],
    previous_onroad: bool,
    previous_standstill: bool,
    onroad_delay: Option<f64>,
    setup: bool,
    show_plot_mode: i32,
    pub in_plot_mode: bool,
    scroll_home: Rc<Cell<bool>>,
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
        let mut road = Road::with_camera(context.clone(), canvas, recording, camera)?;
        let scroll_home = Rc::new(Cell::new(false));
        let request = scroll_home.clone();
        road.state_mut().click = Some(Box::new(move || request.set(true)));
        let road = WidgetHandle::new(road);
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
            children,
            previous_onroad: false,
            previous_standstill: false,
            onroad_delay: None,
            setup: false,
            show_plot_mode: 0,
            in_plot_mode: false,
            scroll_home,
            timeout,
        })
    }
    fn scroll(&mut self, index: usize) -> Result<(), Error> {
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
        if stack.contains(onboarding) {
            return Ok(());
        }
        let started = context.ui.borrow().started;
        if started != self.previous_onroad {
            self.previous_onroad = started;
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
            let plot = context.params.integer("ShowPlotMode")?;
            let connected = context.params.boolean("ClusterHudConnected")?;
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
        Ok(())
    }
    pub fn paint(
        &mut self,
        state: &WidgetState,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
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
        self.scroller.state.enabled = state.enabled.get().into();
        let result = self.scroller.render(frame, draw)?;
        if self.scroll_home.replace(false) {
            self.scroll(1)?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        context::{Actions, Event, PrimeStatus, Translations},
        device::{Config as DeviceConfig, Device},
        params::store::Store,
        state::{ModelStatus, UiState},
    };
    use openpilot_cereal::log_capnp::event;
    use openpilot_messaging::runtime::SubMaster;
    use openpilot_ui_framework::{
        geometry::{MouseEvent, Point},
        keys::KeyboardInput,
        multilang::Multilang,
        stack::NavigationStack,
        widget::NavigationQueue,
    };
    use std::{path::PathBuf, sync::Arc};
    use tempfile::tempdir;

    #[derive(Default)]
    struct StubWidget {
        state: WidgetState,
    }
    impl Widget for StubWidget {
        fn state(&self) -> &WidgetState {
            &self.state
        }
        fn state_mut(&mut self) -> &mut WidgetState {
            &mut self.state
        }
        fn paint(&mut self, _: &Frame<'_>, _: &mut dyn Draw) -> Result<RenderResult, Error> {
            Ok(RenderResult::None)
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
            now_monotonic: Rc::new(|| 10.0),
            model_status: Rc::new(|| Ok(ModelStatus::default())),
            now_wall: Rc::new(chrono::Local::now),
            source_root: tmp.path().into(),
            persist_root: tmp.path().into(),
            callbacks: Rc::default(),
        }
    }

    fn test_compact(context: &Context) -> Compact {
        let children: [WidgetHandle; 4] = std::array::from_fn(|index| {
            let handle = WidgetHandle::new(StubWidget::default());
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
        for child in &children {
            scroller
                .add(Box::new(shared::Shared::new(child.clone()).unwrap()))
                .unwrap();
        }
        let timeout = Rc::new(Cell::new(false));
        let request = timeout.clone();
        context.listen(
            Event::InteractiveTimeout,
            Callback::new(move |()| request.set(true)),
        );
        Compact {
            scroller,
            settings: WidgetHandle::new(StubWidget::default()),
            alerts: children[0].clone(),
            road: children[2].clone(),
            children,
            previous_onroad: false,
            previous_standstill: false,
            onroad_delay: None,
            setup: true,
            show_plot_mode: 0,
            in_plot_mode: false,
            scroll_home: Rc::new(Cell::new(false)),
            timeout,
        }
    }

    fn frame<'a>(
        now: f64,
        keyboard: &'a KeyboardInput,
        navigation: &'a NavigationQueue,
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
            events: &[],
            last_event: MouseEvent::default(),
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
}
