//! Compact Jetlink USB, model picker and Wi-Fi sharing settings
//! (`openpilot/selfdrive/ui/mici/layouts/settings/jetlink.py`).
pub mod adapter;
mod assets;
mod model_page;
pub mod models;
pub mod park;
mod printable_ranges;
pub mod wifi;
mod wifi_page;

#[cfg(test)]
mod tests;

pub use model_page::JetlinkModelPage;
pub use park::{editable, editable_with};
pub use wifi_page::JetlinkWifiPage;

use crate::{
    context::{Action, Context},
    mici::widgets::big_button::{BigButton, Kind},
    params::{store::Store, Read},
};
use assets::JetlinkAssets;
use openpilot_ui_framework::{
    callback::Callback,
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
    path::PathBuf,
    rc::Rc,
};

const USB_INDEX: usize = 0;
const MODEL_INDEX: usize = 1;
const WIFI_INDEX: usize = 2;

#[derive(Clone)]
pub enum CatalogSource {
    Native,
    File(PathBuf),
    Empty,
}

/// Runtime dependencies for Jetlink settings (overridable in unit tests).
#[derive(Clone)]
pub struct JetlinkEnv {
    pub shm_dir: Option<PathBuf>,
    pub status_paths: adapter::StatusPaths,
    pub catalog: CatalogSource,
    pub boot_id: Option<String>,
    pub now_ns: Rc<dyn Fn() -> u64>,
    pub wifi_rpc: wifi::Rpc,
}

impl JetlinkEnv {
    pub fn native() -> Self {
        Self {
            shm_dir: None,
            status_paths: adapter::StatusPaths::native(),
            catalog: CatalogSource::Native,
            boot_id: None,
            now_ns: Rc::new(openpilot_jetlink::now_ns),
            wifi_rpc: wifi::native_rpc(),
        }
    }

    pub fn in_park(&self) -> bool {
        match &self.shm_dir {
            Some(dir) => park::in_park_in(dir, (self.now_ns)()),
            None => park::in_park(),
        }
    }

    pub fn park_request(&self) -> Option<u64> {
        match &self.shm_dir {
            Some(dir) => park::request_in(dir, (self.now_ns)()),
            None => park::request(),
        }
    }

    pub fn editable(&self, context: &Context) -> bool {
        park::editable_with(context.ui.borrow().started, self.in_park())
    }

    pub fn additions(&self) -> Vec<models::ModelEntry> {
        match &self.catalog {
            CatalogSource::Native => models::additions(),
            CatalogSource::File(path) => models::additions_from(path),
            CatalogSource::Empty => Vec::new(),
        }
    }

    pub fn boot_id(&self) -> String {
        self.boot_id.clone().unwrap_or_else(models::boot_id)
    }

    pub fn status_label(&self, offroad: bool, params: &impl Read) -> String {
        let now_s = (self.now_ns)() as f64 / 1e9;
        adapter::status_label_with(offroad, params, &self.status_paths, now_s)
    }

    pub fn choose_model(&self, params: &Store, sha: &str) -> Result<bool, crate::Error> {
        let extra = self.additions();
        let boot = self.boot_id();
        models::choose_model_with(params, sha, &extra, &boot, || {
            let _ = self.park_request();
        })
    }

    pub fn wifi_view(&self, params: &impl Read) -> Result<wifi::WifiSnapshot, crate::Error> {
        wifi::view_with(params, (self.now_ns)(), self.wifi_rpc.as_ref())
    }

    pub fn wifi_find(&self, params: &Store) -> Result<bool, crate::Error> {
        let in_park = self.in_park();
        wifi::find_with(params, in_park, (self.now_ns)(), self.wifi_rpc.as_ref())
    }

    pub fn wifi_trust(&self, params: &Store, peer: &str) -> Result<bool, crate::Error> {
        let in_park = self.in_park();
        wifi::trust_with(
            params,
            peer,
            in_park,
            (self.now_ns)(),
            self.wifi_rpc.as_ref(),
        )
    }

    pub fn wifi_sync(&self, params: &Store, peer: &str) -> Result<bool, crate::Error> {
        let in_park = self.in_park();
        wifi::sync_with(
            params,
            peer,
            in_park,
            (self.now_ns)(),
            self.wifi_rpc.as_ref(),
        )
    }

    pub fn wifi_stop(
        &self,
        params: &Store,
        peer: Option<&str>,
        expected_config: &wifi::WifiConfig,
    ) -> Result<bool, crate::Error> {
        let in_park = self.in_park();
        wifi::stop_with(
            params,
            peer,
            expected_config,
            in_park,
            (self.now_ns)(),
            self.wifi_rpc.as_ref(),
        )
    }
}

pub struct JetlinkSettingsLayout {
    state: WidgetState,
    context: Context,
    env: JetlinkEnv,
    pub scroller: Scroller,
    refresh_at: Rc<Cell<f64>>,
    pending_nav: Rc<RefCell<VecDeque<NavigationRequest>>>,
}

impl JetlinkSettingsLayout {
    pub fn create(context: Context, canvas: &mut Canvas) -> Result<WidgetHandle, Error> {
        let assets = JetlinkAssets::load(canvas)?;
        Self::create_with(context, assets, JetlinkEnv::native())
    }

    pub(crate) fn create_with(
        context: Context,
        assets: JetlinkAssets,
        env: JetlinkEnv,
    ) -> Result<WidgetHandle, Error> {
        let fps = context.target_fps();
        let self_handle: Rc<RefCell<Option<WeakWidgetHandle>>> = Rc::new(RefCell::new(None));
        let content = Self::new_with(context, assets, env, self_handle.clone())?;
        let widget = WidgetHandle::new(NavWidget::new(Box::new(content), fps, 240.0));
        *self_handle.borrow_mut() = Some(widget.downgrade());
        Ok(widget)
    }

    pub(crate) fn new_with(
        context: Context,
        assets: JetlinkAssets,
        env: JetlinkEnv,
        self_handle: Rc<RefCell<Option<WeakWidgetHandle>>>,
    ) -> Result<Self, Error> {
        let mut scroller = Scroller::new(true, false, !context.pc, context.target_fps());
        scroller.indicator = Some(assets.scroll_indicator);
        let refresh_at = Rc::new(Cell::new(0.0));
        let pending_nav: Rc<RefCell<VecDeque<NavigationRequest>>> =
            Rc::new(RefCell::new(VecDeque::new()));
        let initial_enabled = context.params.boolean(adapter::USB_KEY).unwrap_or(false);

        let mut usb = assets.button("Jetlink USB")?;
        usb.kind = Kind::Toggle(initial_enabled);
        {
            let ctx_e = context.clone();
            let env_e = env.clone();
            usb.state.enabled = Property::Dynamic(Box::new(move || env_e.editable(&ctx_e)));
            let ctx_t = context.clone();
            let env_t = env.clone();
            let refresh_t = refresh_at.clone();
            usb.changed = Some(Callback::new(move |enabled| {
                if env_t.editable(&ctx_t) {
                    match ctx_t.params.put_bool(adapter::USB_KEY, enabled) {
                        Ok(()) => {
                            if enabled {
                                let _ = env_t.park_request();
                            }
                        }
                        Err(error) => ctx_t.actions.push(Action::Failure(error)),
                    }
                }
                refresh_t.set(0.0);
            }));
        }
        scroller.add(Box::new(usb))?;

        let mut model = assets.button("Jetlink 모델")?;
        model.state.visible = initial_enabled.into();
        {
            let ctx_e = context.clone();
            let env_e = env.clone();
            model.state.enabled = Property::Dynamic(Box::new(move || env_e.editable(&ctx_e)));
            let ctx_c = context.clone();
            let env_c = env.clone();
            let settings_c = self_handle;
            let refresh_c = refresh_at.clone();
            let nav_c = pending_nav.clone();
            model.state.click = Some(Box::new(move || {
                match JetlinkModelPage::new_with(
                    ctx_c.clone(),
                    assets,
                    env_c.clone(),
                    settings_c.clone(),
                    refresh_c.clone(),
                    None,
                ) {
                    Ok(page) => nav_c
                        .borrow_mut()
                        .push_back(NavigationRequest::Push(WidgetHandle::new(
                            page.navigation(),
                        ))),
                    Err(error) => ctx_c.actions.push(Action::Failure(error.into())),
                }
            }));
        }
        scroller.add(Box::new(model))?;

        let mut wifi_btn = assets.button("Jetson Wi-Fi")?;
        wifi_btn.state.visible = initial_enabled.into();
        {
            let ctx_e = context.clone();
            let env_e = env.clone();
            wifi_btn.state.enabled = Property::Dynamic(Box::new(move || env_e.editable(&ctx_e)));
            let ctx_c = context.clone();
            let env_c = env.clone();
            let refresh_c = refresh_at.clone();
            let nav_c = pending_nav.clone();
            wifi_btn.state.click = Some(Box::new(move || {
                match JetlinkWifiPage::new_with(
                    ctx_c.clone(),
                    assets,
                    env_c.clone(),
                    refresh_c.clone(),
                ) {
                    Ok(page) => nav_c
                        .borrow_mut()
                        .push_back(NavigationRequest::Push(WidgetHandle::new(
                            page.navigation(),
                        ))),
                    Err(error) => ctx_c.actions.push(Action::Failure(error.into())),
                }
            }));
        }
        scroller.add(Box::new(wifi_btn))?;

        Ok(Self {
            state: WidgetState::default(),
            context,
            env,
            scroller,
            refresh_at,
            pending_nav,
        })
    }

    fn button_mut(&mut self, index: usize) -> Result<&mut BigButton, Error> {
        self.scroller
            .item_mut(index)
            .and_then(|item| (item as &mut dyn std::any::Any).downcast_mut::<BigButton>())
            .ok_or(Error::Contract("Mici jetlink button missing"))
    }

    pub(crate) fn refresh(&mut self) -> Result<(), Error> {
        let mut usb_value = String::new();
        let enabled = self.context.params.boolean(adapter::USB_KEY)?;
        self.button_mut(MODEL_INDEX)?.state.visible = enabled.into();
        self.button_mut(WIFI_INDEX)?.state.visible = enabled.into();
        if enabled {
            let snapshot = self.env.wifi_view(self.context.params.as_ref())?;
            let label = snapshot.label();
            let wifi_btn = self.button_mut(WIFI_INDEX)?;
            if wifi_btn.value != label {
                wifi_btn.value = label.to_owned();
            }
            let extra = self.env.additions();
            let sha = models::selected_sha_with(self.context.params.as_ref(), &extra);
            let name = models::lookup_with(&sha, &extra)
                .map(|entry| entry.name)
                .unwrap_or_default();
            let model_btn = self.button_mut(MODEL_INDEX)?;
            if model_btn.value != name {
                model_btn.value = name;
            }
            let is_editable = self.env.editable(&self.context);
            usb_value = self
                .env
                .status_label(is_editable, self.context.params.as_ref());
        }
        let usb_btn = self.button_mut(USB_INDEX)?;
        if usb_btn.value != usb_value {
            usb_btn.value = usb_value;
        }
        usb_btn.set_checked(enabled);
        Ok(())
    }
}

impl Widget for JetlinkSettingsLayout {
    fn state(&self) -> &WidgetState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }
    fn show(&mut self, frame: &Frame<'_>) {
        self.scroller.show(frame);
        self.refresh_at.set(0.0);
    }
    fn hide(&mut self, frame: &Frame<'_>) {
        self.scroller.hide(frame);
    }
    fn update(&mut self, frame: &Frame<'_>, _: &mut dyn Draw) -> Result<(), Error> {
        if frame.monotonic >= self.refresh_at.get() {
            self.refresh_at.set(frame.monotonic + 1.0);
            self.refresh()?;
        }
        Ok(())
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
