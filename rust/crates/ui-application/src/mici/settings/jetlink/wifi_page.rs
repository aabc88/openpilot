//! Parked USB Wi-Fi sharing controls (`jetlink.py:JetlinkWifiPage`, `jetlinkd-rs` RPC).
use super::{
    assets::JetlinkAssets,
    wifi::{PrimaryAction, StopAction},
    JetlinkEnv,
};
use crate::context::{Action, Context};
use openpilot_ui_framework::{
    canvas::Canvas,
    draw::Draw,
    navigation::NavWidget,
    scroller::Scroller,
    widget::{Frame, Property, RenderResult, Widget, WidgetState},
    Error,
};
use std::{cell::Cell, rc::Rc};

pub const INFO_TEXT: &str = "Share current Wi-Fi\npassword over USB\nwhile parked.";

pub struct JetlinkWifiPage {
    state: WidgetState,
    pub scroller: Scroller,
    dismiss: Rc<Cell<bool>>,
    fps: f64,
}

impl JetlinkWifiPage {
    pub fn new(context: Context, canvas: &mut Canvas) -> Result<Self, Error> {
        let assets = JetlinkAssets::load(canvas)?;
        Self::new_with(context, assets, JetlinkEnv::native(), Rc::new(Cell::new(0.0)))
    }

    pub(crate) fn new_with(
        context: Context,
        assets: JetlinkAssets,
        env: JetlinkEnv,
        refresh_at: Rc<Cell<f64>>,
    ) -> Result<Self, Error> {
        let fps = context.target_fps();
        let mut scroller = Scroller::new(true, false, !context.pc, fps);
        scroller.indicator = Some(assets.scroll_indicator);
        let dismiss = Rc::new(Cell::new(false));

        let snapshot = env.wifi_view(context.params.as_ref())?;
        let primary = snapshot.primary_action();
        let stop = snapshot.stop_action();
        let saved_config = snapshot.saved_config;

        let mut info = assets.button("")?;
        info.set_grey();
        info.value = INFO_TEXT.to_owned();
        scroller.add(Box::new(info))?;

        let (mut action, action_can_run) = match primary {
            PrimaryAction::Sync {
                peer,
                value,
                can_run,
            } => {
                let mut button = assets.button("Sync now")?;
                button.value = value.to_owned();
                let ctx = context.clone();
                let env_c = env.clone();
                let dismiss_c = dismiss.clone();
                let refresh_c = refresh_at.clone();
                button.state.click = Some(Box::new(move || {
                    if !can_run || !env_c.editable(&ctx) {
                        return;
                    }
                    match env_c.wifi_sync(&ctx.params, &peer) {
                        Ok(true) => {
                            refresh_c.set(0.0);
                            dismiss_c.set(true);
                        }
                        Ok(false) => refresh_c.set(0.0),
                        Err(error) => ctx.actions.push(Action::Failure(error)),
                    }
                }));
                (button, can_run)
            }
            PrimaryAction::Trust { peer, can_run } => {
                let mut button = assets.button("Trust Jetson")?;
                button.value = peer[..12].to_owned();
                let ctx = context.clone();
                let env_c = env.clone();
                let dismiss_c = dismiss.clone();
                let refresh_c = refresh_at.clone();
                button.state.click = Some(Box::new(move || {
                    if !can_run || !env_c.editable(&ctx) {
                        return;
                    }
                    match env_c.wifi_trust(&ctx.params, &peer) {
                        Ok(true) => {
                            refresh_c.set(0.0);
                            dismiss_c.set(true);
                        }
                        Ok(false) => refresh_c.set(0.0),
                        Err(error) => ctx.actions.push(Action::Failure(error)),
                    }
                }));
                (button, can_run)
            }
            PrimaryAction::Find { value, can_run } => {
                let mut button = assets.button("Find Jetson")?;
                button.value = value.to_owned();
                let ctx = context.clone();
                let env_c = env.clone();
                let dismiss_c = dismiss.clone();
                let refresh_c = refresh_at.clone();
                button.state.click = Some(Box::new(move || {
                    if !can_run || !env_c.editable(&ctx) {
                        return;
                    }
                    match env_c.wifi_find(&ctx.params) {
                        Ok(true) => {
                            refresh_c.set(0.0);
                            dismiss_c.set(true);
                        }
                        Ok(false) => refresh_c.set(0.0),
                        Err(error) => ctx.actions.push(Action::Failure(error)),
                    }
                }));
                (button, can_run)
            }
        };

        let ctx_e = context.clone();
        let env_e = env.clone();
        action.state.enabled =
            Property::Dynamic(Box::new(move || action_can_run && env_e.editable(&ctx_e)));
        scroller.add(Box::new(action))?;

        if let Some(StopAction { peer, can_run }) = stop {
            let mut disable = assets.button("Stop sharing")?;
            disable.value = "keeps saved Wi-Fi".into();
            let ctx_e = context.clone();
            let env_e = env.clone();
            disable.state.enabled =
                Property::Dynamic(Box::new(move || can_run && env_e.editable(&ctx_e)));
            let ctx = context.clone();
            let env_c = env.clone();
            let dismiss_c = dismiss.clone();
            let refresh_c = refresh_at;
            disable.state.click = Some(Box::new(move || {
                if !can_run || !env_c.editable(&ctx) {
                    return;
                }
                match env_c.wifi_stop(&ctx.params, peer.as_deref(), &saved_config) {
                    Ok(true) => {
                        refresh_c.set(0.0);
                        dismiss_c.set(true);
                    }
                    Ok(false) => refresh_c.set(0.0),
                    Err(error) => ctx.actions.push(Action::Failure(error)),
                }
            }));
            scroller.add(Box::new(disable))?;
        }

        Ok(Self {
            state: WidgetState::default(),
            scroller,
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

    #[cfg(test)]
    pub(crate) fn dismiss_requested(&self) -> bool {
        self.dismiss.get()
    }
}

impl Widget for JetlinkWifiPage {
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
        self.scroller.render(frame, draw)
    }
}
