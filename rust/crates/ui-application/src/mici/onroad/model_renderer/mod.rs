mod drawing;
mod geometry;
mod gradient;
pub mod lead_bar;
pub mod lead_info;
mod radar;
#[cfg(test)]
mod tests;

pub use drawing::{lateral_only_path, LATERAL_ONLY_COLORS};

use crate::{
    cache::TimedCache,
    context::Context,
    onroad::model_renderer::{common::Common, input::Input},
    state::Status,
    Error,
};
use lead_bar::{
    read_lead_info_param, render_lead_bar, AlignmentCache, LeadBar, LeadBarFrame,
};
use openpilot_ui_framework::{
    draw::Draw,
    polygon::Gradient,
    widget::{Frame, RenderResult, Widget, WidgetState},
};
use serde::Serialize;

#[derive(Serialize)]
pub struct RadarItem {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub text: String,
    pub color: u32,
    pub star: bool,
}

#[derive(Serialize)]
pub struct Filters {
    pub throttle: f64,
    pub acceleration: f32,
    pub acceleration_slow: f32,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            throttle: 1.,
            acceleration: 0.,
            acceleration_slow: 0.,
        }
    }
}

pub struct ModelRenderer {
    overlay: openpilot_ui_framework::overlay::PaintLayer<Option<crate::overlay_state::ModelKey>>,
    overlay_state: Option<crate::overlay_state::Shared>,
    clock: crate::display_clock::DisplayClock,
    widget: WidgetState,
    context: Context,
    pub common: Common,
    pub filters: Filters,
    radar_frame: i64,
    clip_ready: bool,
    pub lead_bar: LeadBar,
    lead_bar_context: Option<(i64, [f32; 4])>,
    lead_info_param: TimedCache<bool>,
    alignment: AlignmentCache,
    pub radar_items: Vec<RadarItem>,
    pub gradient: Gradient,
}

impl ModelRenderer {
    pub fn new(context: Context) -> Result<Self, Error> {
        let now = (context.now_monotonic)();
        let mut lead_info_param = TimedCache::new(true);
        lead_info_param.refresh(now, || read_lead_info_param(context.params.as_ref()));
        let alignment = AlignmentCache::new(context.params.as_ref(), now);
        Ok(Self {
            overlay: openpilot_ui_framework::overlay::PaintLayer::new(0),
            overlay_state: None,
            clock: Default::default(),
            widget: WidgetState::default(),
            common: Common::new(&context)?,
            context,
            filters: Filters::default(),
            radar_frame: -1,
            clip_ready: false,
            lead_bar: LeadBar::new(),
            lead_bar_context: None,
            lead_info_param,
            alignment,
            radar_items: Vec::new(),
            gradient: Gradient::new((0., 1.), (0., 0.), Vec::new(), Vec::new()),
        })
    }

    pub fn set_overlay_state(&mut self, state: crate::overlay_state::Shared) {
        self.overlay_state = Some(state);
    }

    pub fn set_transform(&mut self, transform: [[f64; 3]; 3]) {
        self.common.projection.set_transform(transform);
        self.common.transform_dirty = true;
    }

    fn draw_lead_bar(&mut self, draw: &mut dyn Draw) -> Result<(), Error> {
        let (started, started_frame, metric) = {
            let ui = self.context.ui.borrow();
            (ui.started, ui.started_frame, ui.realtime.value.is_metric)
        };
        let rect = self.widget.rect;
        let current = (started_frame, [rect.x, rect.y, rect.width, rect.height]);
        if self.lead_bar_context != Some(current) {
            self.lead_bar.reset();
            self.lead_bar_context = Some(current);
        }
        if !started || !self.common.longitudinal {
            self.lead_bar.reset();
            return Ok(());
        }

        let now = (self.context.now_monotonic)();
        let lead_info = *self
            .lead_info_param
            .refresh(now, || read_lead_info_param(self.context.params.as_ref()));
        let subscriber = self.context.messages.borrow();
        let sm = &subscriber.state;
        let alignment = self
            .alignment
            .resolve(sm, self.context.params.as_ref(), now);
        render_lead_bar(
            &mut self.lead_bar,
            &mut self.lead_bar_context,
            sm,
            &LeadBarFrame {
                started,
                started_frame,
                longitudinal: self.common.longitudinal,
                model_frame: self.common.model_frame,
                clip_ready: self.clip_ready,
                path: &self.common.path.raw,
                path_height: self.common.path_height,
                projection: &self.common.projection,
                rect,
                metric,
                lead_info,
                alignment,
                now,
            },
            draw,
        )
    }

    fn render_model(&mut self, draw: &mut dyn Draw) -> Result<(), Error> {
        self.clock.tick((self.context.now_monotonic)());
        let context = self.context.clone();
        let messages = context.messages.borrow();
        let input = Input::new(&messages.state)?;
        if !input.current(context.ui.borrow().started_frame)? {
            return Ok(());
        }
        self.common.header(&input, self.widget.rect)?;
        self.clip_ready = true;
        let radar = input.valid("radarState")?;
        let radar_frame = input.messages.topic("radarState")?.receive_frame;
        if input.messages.topic("modelV2")?.receive_frame != self.common.model_frame
            || radar_frame != self.radar_frame
            || self.common.transform_dirty
        {
            self.radar_frame = radar_frame;
            if input.messages.topic("modelV2")?.receive_frame != self.common.model_frame {
                self.common.model_frame = input.messages.topic("modelV2")?.receive_frame;
                self.common.raw(input.model)?;
            }
            if self.common.path.raw.is_empty() {
                return Ok(());
            }
            self.update_model(&input)?;
            if context.ui.borrow().slow.show_radar_info > 0 && radar {
                self.update_radar(&input, draw)?;
            } else {
                self.radar_items.clear();
            }
            self.common.transform_dirty = false;
        }
        self.draw_lanes(draw)?;
        let (status, lat_active, show_radar_info) = {
            let ui = context.ui.borrow();
            (ui.status, ui.lat_active, ui.slow.show_radar_info)
        };
        if status != Status::Disengaged || lat_active {
            self.draw_path(&input, draw)?;
        }
        if show_radar_info > 0 {
            self.draw_radar(draw)?;
        }
        Ok(())
    }
}

impl Widget for ModelRenderer {
    fn state(&self) -> &WidgetState {
        &self.widget
    }

    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.widget
    }

    fn paint(
        &mut self,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
    ) -> Result<RenderResult, openpilot_ui_framework::Error> {
        let state = self
            .overlay_state
            .as_ref()
            .map(|s| s.borrow().clone())
            .unwrap_or_default();
        let mut overlay = std::mem::replace(
            &mut self.overlay,
            openpilot_ui_framework::overlay::PaintLayer::new(0),
        );
        let clock = self.context.now_monotonic.clone();
        let result = overlay.paint(
            draw,
            self.widget.rect,
            state.model_key.clone(),
            state.control(frame.index),
            || clock(),
            |draw| Ok(self.render_model(draw)?),
        );
        self.overlay = overlay;
        result?;
        // Animate the small marker every display frame, outside the cached road layer.
        self.draw_lead_bar(draw)?;
        Ok(RenderResult::None)
    }
}
