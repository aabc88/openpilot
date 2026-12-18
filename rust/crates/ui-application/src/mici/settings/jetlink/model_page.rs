//! Model group overview and detail picker (`jetlink.py:JetlinkModelPage`).
use super::{assets::JetlinkAssets, models, JetlinkEnv};
use crate::context::{Action, Context};
use openpilot_ui_framework::{
    canvas::Canvas,
    draw::Draw,
    navigation::NavWidget,
    scroller::Scroller,
    widget::{
        Frame, NavigationRequest, Property, RenderResult, WeakWidgetHandle, Widget, WidgetHandle,
        WidgetState,
    },
    Error,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
};

pub struct JetlinkModelPage {
    state: WidgetState,
    pub scroller: Scroller,
    pending_nav: Rc<RefCell<VecDeque<NavigationRequest>>>,
    dismiss: Rc<Cell<bool>>,
    fps: f64,
}

impl JetlinkModelPage {
    pub fn new(
        context: Context,
        canvas: &mut Canvas,
        settings: WidgetHandle,
        group: Option<String>,
    ) -> Result<Self, Error> {
        let assets = JetlinkAssets::load(canvas)?;
        let slot = Rc::new(RefCell::new(Some(settings.downgrade())));
        Self::new_with(
            context,
            assets,
            JetlinkEnv::native(),
            slot,
            Rc::new(Cell::new(0.0)),
            group,
        )
    }

    pub(crate) fn new_with(
        context: Context,
        assets: JetlinkAssets,
        env: JetlinkEnv,
        settings: Rc<RefCell<Option<WeakWidgetHandle>>>,
        refresh_at: Rc<Cell<f64>>,
        group: Option<String>,
    ) -> Result<Self, Error> {
        let fps = context.target_fps();
        let mut scroller = Scroller::new(true, false, !context.pc, fps);
        scroller.indicator = Some(assets.scroll_indicator);
        let pending_nav: Rc<RefCell<VecDeque<NavigationRequest>>> =
            Rc::new(RefCell::new(VecDeque::new()));
        let dismiss = Rc::new(Cell::new(false));

        let extra = env.additions();
        let groups = models::model_groups_with(&extra);
        let current = models::selected_sha_with(context.params.as_ref(), &extra);

        match group {
            None => {
                for entry in groups {
                    let detail = models::group_detail(&entry, &current);
                    let mut button = assets.button(&entry.title)?;
                    button.value = detail;
                    let ctx_e = context.clone();
                    let env_e = env.clone();
                    button.state.enabled = Property::Dynamic(Box::new(move || env_e.editable(&ctx_e)));

                    let title = entry.title;
                    let ctx_c = context.clone();
                    let env_c = env.clone();
                    let settings_c = settings.clone();
                    let refresh_c = refresh_at.clone();
                    let nav_c = pending_nav.clone();
                    button.state.click = Some(Box::new(move || {
                        match Self::new_with(
                            ctx_c.clone(),
                            assets,
                            env_c.clone(),
                            settings_c.clone(),
                            refresh_c.clone(),
                            Some(title.clone()),
                        ) {
                            Ok(page) => nav_c
                                .borrow_mut()
                                .push_back(NavigationRequest::Push(WidgetHandle::new(
                                    page.navigation(),
                                ))),
                            Err(error) => ctx_c.actions.push(Action::Failure(error.into())),
                        }
                    }));
                    scroller.add(Box::new(button))?;
                }
            }
            Some(group_title) => {
                if let Some(entry) = groups.into_iter().find(|entry| entry.title == group_title) {
                    for model in entry.models {
                        let detail =
                            models::model_detail(&model.sha, model.size, &current, &group_title);
                        let mut button = assets.button(&model.name)?;
                        button.value = detail;
                        button.scroll = true;
                        let ctx_e = context.clone();
                        let env_e = env.clone();
                        button.state.enabled =
                            Property::Dynamic(Box::new(move || env_e.editable(&ctx_e)));

                        let sha = model.sha;
                        let ctx_c = context.clone();
                        let env_c = env.clone();
                        let settings_c = settings.clone();
                        let refresh_c = refresh_at.clone();
                        let nav_c = pending_nav.clone();
                        let dismiss_c = dismiss.clone();
                        button.state.click = Some(Box::new(move || {
                            if !env_c.editable(&ctx_c) {
                                return;
                            }
                            match env_c.choose_model(&ctx_c.params, &sha) {
                                Ok(true) => {
                                    refresh_c.set(0.0);
                                    if let Some(target) = settings_c
                                        .borrow()
                                        .as_ref()
                                        .and_then(WeakWidgetHandle::upgrade)
                                    {
                                        nav_c.borrow_mut().push_back(NavigationRequest::PopTo {
                                            target,
                                            instant: false,
                                            callback: None,
                                        });
                                    } else {
                                        dismiss_c.set(true);
                                    }
                                }
                                Ok(false) => {}
                                Err(error) => ctx_c.actions.push(Action::Failure(error)),
                            }
                        }));
                        scroller.add(Box::new(button))?;
                    }
                }
            }
        }

        Ok(Self {
            state: WidgetState::default(),
            scroller,
            pending_nav,
            dismiss,
            fps,
        })
    }

    pub fn navigation(self) -> NavWidget {
        let dismiss = self.dismiss.clone();
        let fps = self.fps;
        let mut nav = NavWidget::new(Box::new(self), fps, 240.0);
        nav.after_content = Some(Box::new(move |nav, _| {
            if dismiss.replace(false) {
                nav.dismiss(None);
            }
        }));
        nav
    }
}

impl Widget for JetlinkModelPage {
    fn state(&self) -> &WidgetState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }
    fn show(&mut self, frame: &Frame<'_>) {
        self.scroller.show(frame);
    }
    fn hide(&mut self, frame: &Frame<'_>) {
        self.scroller.hide(frame);
    }
    fn paint(&mut self, frame: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
        self.scroller.state.enabled = self.state.enabled.get().into();
        self.scroller.set_rect(self.state.rect);
        let result = self.scroller.render(frame, draw)?;
        for request in self.pending_nav.borrow_mut().drain(..) {
            frame.navigation.push(request);
        }
        Ok(result)
    }
}
