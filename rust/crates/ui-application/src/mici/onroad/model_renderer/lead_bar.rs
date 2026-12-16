//! Short-lived presentation of a lead, independent of detection and control
//! (`openpilot/selfdrive/ui/mici/onroad/lead_bar.py`).
use super::lead_info::{
    lead_info_color, lead_info_text, round_byte, LeadInfo, INFO_NEUTRAL, SPEED_TAU,
};
use crate::{
    cache::TimedCache,
    onroad::model_renderer::{
        math::{float, index},
        points::{ModelPoint, SamplePoint},
        projection::Projection,
    },
    paint::color,
    params::Read,
    state::messages,
    Error,
};
use openpilot_messaging::state::State;
use openpilot_ui_framework::{
    draw::Draw,
    geometry::{Point, Rect},
    text::Font,
    text_layout,
};

pub const TRAVERSE_FINGERPRINT: &str = "CHEVROLET_TRAVERSE";
pub const TRAVERSE_OFFSET_M: f64 = 0.29;
pub const TRAVERSE_SLOPE: f64 = 0.0064;
pub const TRAVERSE_MAX_DISTANCE_M: f64 = 80.0;

/// Display-only lateral alignment of the front radar into the camera frame
/// (`openpilot/selfdrive/car/radar_display_alignment.py`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RadarDisplayAlignment {
    pub offset_m: f64,
    pub slope: f64,
}

impl RadarDisplayAlignment {
    pub fn for_fingerprint(fingerprint: &str) -> Option<Self> {
        (fingerprint == TRAVERSE_FINGERPRINT).then_some(Self {
            offset_m: TRAVERSE_OFFSET_M,
            slope: TRAVERSE_SLOPE,
        })
    }

    pub fn shift(self, distance: f64) -> f64 {
        self.offset_m + self.slope * distance.min(TRAVERSE_MAX_DISTANCE_M).max(0.0)
    }

    /// Right-positive radar lateral (model frame) -> camera frame.
    pub fn right(self, distance: f64, lateral: f64) -> f64 {
        if !distance.is_finite() || !lateral.is_finite() {
            return lateral;
        }
        lateral - self.shift(distance)
    }

    /// Left-positive radar `yRel` (`radarState` / `liveTracks`) -> camera frame.
    pub fn left(self, distance: f64, y_rel: f64) -> f64 {
        if !distance.is_finite() || !y_rel.is_finite() {
            return y_rel;
        }
        y_rel + self.shift(distance)
    }
}

/// Caches Traverse radar display alignment across live `carParams` messages and
/// `CarParamsPersistent` (5 s cadence, matching `ui_state.py`).
#[derive(Clone, Debug)]
pub struct AlignmentCache {
    persistent_fingerprint: TimedCache<Option<String>>,
    live_params_frame: i64,
    live_fingerprint: Option<String>,
    alignment_fingerprint: Option<String>,
    alignment: Option<RadarDisplayAlignment>,
}

impl Default for AlignmentCache {
    fn default() -> Self {
        Self {
            persistent_fingerprint: TimedCache::with_interval(None, 5.0),
            live_params_frame: -1,
            live_fingerprint: None,
            alignment_fingerprint: None,
            alignment: None,
        }
    }
}

impl AlignmentCache {
    pub fn new(params: &dyn Read, now: f64) -> Self {
        let mut cache = Self::default();
        cache
            .persistent_fingerprint
            .refresh(now, || -> Result<Option<String>, Error> {
                Ok(params
                    .bytes("CarParamsPersistent")?
                    .as_deref()
                    .and_then(decode_car_fingerprint))
            });
        cache
    }

    pub fn resolve(
        &mut self,
        sm: &State,
        params: &dyn Read,
        now: f64,
    ) -> Option<RadarDisplayAlignment> {
        if let Ok(topic) = sm.topic("carParams") {
            if topic.seen && topic.receive_frame != self.live_params_frame {
                self.live_params_frame = topic.receive_frame;
                self.live_fingerprint = topic
                    .event()
                    .ok()
                    .and_then(|event| match event.which().ok()? {
                        openpilot_cereal::log_capnp::event::Which::CarParams(cp) => {
                            let text = cp.ok()?.get_car_fingerprint().ok()?.to_str().ok()?;
                            (!text.is_empty()).then(|| text.to_owned())
                        }
                        _ => None,
                    });
            }
        }
        let fingerprint = if self.live_fingerprint.is_some() {
            self.live_fingerprint.as_deref()
        } else {
            self.persistent_fingerprint
                .refresh(now, || -> Result<Option<String>, Error> {
                    Ok(params
                        .bytes("CarParamsPersistent")?
                        .as_deref()
                        .and_then(decode_car_fingerprint))
                })
                .as_deref()
        };
        if fingerprint != self.alignment_fingerprint.as_deref() {
            self.alignment_fingerprint = fingerprint.map(str::to_owned);
            self.alignment = fingerprint.and_then(RadarDisplayAlignment::for_fingerprint);
        }
        self.alignment
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LeadBarTarget {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub radar: bool,
    pub track_id: i32,
    pub info: Option<LeadInfo>,
    /// `(x, y, width, height)` the label must stay inside.
    pub bounds: Option<(f64, f64, f64, f64)>,
}

impl LeadBarTarget {
    pub const fn new(x: f64, y: f64, width: f64, radar: bool) -> Self {
        Self {
            x,
            y,
            width,
            radar,
            track_id: -1,
            info: None,
            bounds: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LeadBar {
    pub alpha: f64,
    target: Option<LeadBarTarget>,
    geometry: Option<(f64, f64, f64)>,
    previous: Option<f64>,
    v_rel_shown: Option<f64>,
}

impl LeadBar {
    pub const RADAR_COLOR: (u8, u8, u8) = (32, 216, 106);
    pub const VISION_COLOR: (u8, u8, u8) = (80, 190, 255);
    pub const HEIGHT: f64 = 3.0;
    pub const FADE_IN: f64 = 0.18;
    pub const FADE_OUT: f64 = 0.20;
    pub const POSITION_TAU: f64 = 0.10;
    pub const SPEED_SIZE: f64 = 17.0;
    pub const DISTANCE_SIZE: f64 = 14.0;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.alpha = 0.0;
        self.target = None;
        self.geometry = None;
        self.previous = None;
        self.v_rel_shown = None;
    }

    pub fn geometry(&self) -> Option<(f64, f64, f64)> {
        self.geometry
    }

    pub fn target(&self) -> Option<LeadBarTarget> {
        self.target
    }

    pub fn v_rel_shown(&self) -> Option<f64> {
        self.v_rel_shown
    }

    pub fn draw(
        &mut self,
        draw: &mut dyn Draw,
        target: Option<LeadBarTarget>,
        now: f64,
    ) -> Result<(), openpilot_ui_framework::Error> {
        if !now.is_finite() {
            self.reset();
            return Ok(());
        }
        let mut dt = match self.previous {
            None => 0.0,
            Some(previous) => now - previous,
        };
        if dt < 0.0 || dt > 0.5 {
            self.reset();
            dt = 0.0;
        }
        self.previous = Some(now);

        let target = target.filter(|t| {
            t.width > 0.0 && t.x.is_finite() && t.y.is_finite() && t.width.is_finite()
        });
        if let Some(t) = target {
            // Do not slide the old marker across the screen onto a different radar car.
            let replaced = self.target.is_some_and(|prev| {
                prev.radar
                    && t.radar
                    && prev.track_id >= 0
                    && t.track_id >= 0
                    && prev.track_id != t.track_id
            });
            let geometry = (t.x, t.y, t.width.clamp(24.0, 140.0));
            if self.geometry.is_none() || replaced {
                self.geometry = Some(geometry);
                self.alpha = 0.0;
                self.v_rel_shown = None;
                dt = 0.0;
            } else if let Some((ox, oy, ow)) = self.geometry {
                let blend = 1.0 - (-dt / Self::POSITION_TAU).exp();
                self.geometry = Some((
                    ox + blend * (geometry.0 - ox),
                    oy + blend * (geometry.1 - oy),
                    ow + blend * (geometry.2 - ow),
                ));
            }
            self.target = Some(t);
            self.alpha = (self.alpha + dt / Self::FADE_IN).min(1.0);
        } else {
            self.alpha = (self.alpha - dt / Self::FADE_OUT).max(0.0);
            if self.alpha <= 1e-6 {
                self.alpha = 0.0;
                self.target = None;
                self.geometry = None;
                self.v_rel_shown = None;
            }
        }

        let (Some((x, y, width)), Some(shown_target)) = (self.geometry, self.target) else {
            return Ok(());
        };
        if self.alpha <= 0.0 {
            return Ok(());
        }

        let (r, g, b) = if shown_target.radar {
            Self::RADAR_COLOR
        } else {
            Self::VISION_COLOR
        };
        // A thin dark underlay keeps the small bar visible over bright camera pixels.
        draw.rounded_segments(
            Rect {
                x: float(x - width / 2.0 - 1.0),
                y: float(y - 1.0),
                width: float(width + 2.0),
                height: float(Self::HEIGHT + 2.0),
            },
            1.0,
            6,
            color(0, 0, 0, round_byte(160.0 * self.alpha)),
            false,
        )?;
        draw.rounded_segments(
            Rect {
                x: float(x - width / 2.0),
                y: float(y),
                width: float(width),
                height: float(Self::HEIGHT),
            },
            1.0,
            6,
            color(r, g, b, round_byte(255.0 * self.alpha)),
            false,
        )?;
        if let Some(t) = target {
            self.update_info_speed(t.info, dt);
        }
        self.draw_info(draw, shown_target, x, y, width)
    }

    fn update_info_speed(&mut self, info: Option<LeadInfo>, dt: f64) {
        let Some(info) = info.filter(|i| i.v_rel.is_finite() && i.d_rel.is_finite()) else {
            self.v_rel_shown = None;
            return;
        };
        match self.v_rel_shown {
            None => self.v_rel_shown = Some(info.v_rel),
            Some(ref mut shown) => {
                *shown += (1.0 - (-dt / SPEED_TAU).exp()) * (info.v_rel - *shown);
            }
        }
    }

    /// Relative speed and distance at the lead's top-right corner (the bar is
    /// 0.8 of the car, a car is ~0.6 as tall as wide), fading with the bar.
    fn draw_info(
        &self,
        draw: &mut dyn Draw,
        target: LeadBarTarget,
        x: f64,
        y: f64,
        width: f64,
    ) -> Result<(), openpilot_ui_framework::Error> {
        let (Some(info), Some(v_rel_shown)) = (target.info, self.v_rel_shown) else {
            return Ok(());
        };
        let (speed_text, distance_text) = lead_info_text(info, v_rel_shown);
        let speed = text_layout::measure(draw, Font::Bold, &speed_text, Self::SPEED_SIZE, 0.0);
        let distance =
            text_layout::measure(draw, Font::Bold, &distance_text, Self::DISTANCE_SIZE, 0.0);
        let pad = 4.0;
        let box_w = f64::from(speed.x).max(f64::from(distance.x)) + pad * 2.0;
        let box_h = f64::from(speed.y) + f64::from(distance.y) + pad * 2.0 - 2.0;
        let car_width = width / 0.8;
        let mut left = x + car_width / 2.0 + 2.0;
        let mut top = y - car_width * 0.6 - box_h / 2.0;
        if let Some((bx, by, bw, bh)) = target.bounds {
            if left + box_w > bx + bw && x - car_width / 2.0 - 2.0 - box_w >= bx {
                // No room at the right edge: top-left instead of covering the car.
                left = x - car_width / 2.0 - 2.0 - box_w;
            }
            left = left.max(bx).min(bx + bw - box_w);
            top = top.max(by).min(by + bh - box_h);
        }
        let a = self.alpha;
        draw.rounded_segments(
            Rect {
                x: float(left),
                y: float(top),
                width: float(box_w),
                height: float(box_h),
            },
            0.3,
            6,
            color(0, 0, 0, round_byte(150.0 * a)),
            false,
        )?;
        let (sr, sg, sb) = lead_info_color(v_rel_shown * 3.6);
        text_layout::draw_text(
            draw,
            Font::Bold,
            &speed_text,
            Point {
                x: float(left + pad),
                y: float(top + pad - 1.0),
            },
            Self::SPEED_SIZE,
            0.0,
            color(sr, sg, sb, round_byte(255.0 * a)),
        )?;
        let (nr, ng, nb) = INFO_NEUTRAL;
        text_layout::draw_text(
            draw,
            Font::Bold,
            &distance_text,
            Point {
                x: float(left + pad),
                y: float(top + pad - 3.0 + f64::from(speed.y)),
            },
            Self::DISTANCE_SIZE,
            0.0,
            color(nr, ng, nb, round_byte(235.0 * a)),
        )?;
        Ok(())
    }
}

/// Extracted `radarState.leadOne` fields used to project the lead bar.
#[derive(Clone, Copy, Debug)]
pub struct LeadSample {
    pub status: bool,
    pub d_rel: f64,
    pub y_rel: f64,
    pub v_rel: f64,
    pub radar: bool,
    pub track_id: i32,
}

/// Geometry and display flags needed to project a [`LeadSample`] into a [`LeadBarTarget`].
pub struct ProjectionInputs<'a> {
    pub path: &'a [ModelPoint],
    pub path_height: f64,
    pub projection: &'a Projection,
    pub rect: Rect,
    pub alignment: Option<RadarDisplayAlignment>,
    pub metric: bool,
    pub lead_info: bool,
}

/// Python `model_renderer._draw_lead_bar`'s `fresh(service, max_age)` gate.
pub fn topic_fresh(
    sm: &State,
    name: &str,
    started_frame: i64,
    now: f64,
    max_age: Option<f64>,
) -> bool {
    let Ok(topic) = sm.topic(name) else {
        return false;
    };
    topic.valid
        && topic.alive
        && topic.receive_frame > 0
        && topic.receive_frame >= started_frame
        && max_age.is_none_or(|limit| (0.0..=limit).contains(&(now - topic.receive_time)))
}

/// Project `radarState.leadOne` onto the viewport base, returning `None` when
/// invalid or outside the viewport (offscreen targets are never clamped).
pub fn project_lead_target(lead: LeadSample, inputs: &ProjectionInputs<'_>) -> Option<LeadBarTarget> {
    if inputs.path.is_empty()
        || !lead.status
        || !lead.d_rel.is_finite()
        || !lead.y_rel.is_finite()
        || lead.d_rel <= 0.0
    {
        return None;
    }
    let idx = index(inputs.path, lead.d_rel);
    let z = f64::from(inputs.path[idx].0[2]) + inputs.path_height;
    let mut y_rel = lead.y_rel;
    if lead.radar {
        if let Some(alignment) = inputs.alignment {
            // Display only: radarState itself is untouched.
            y_rel = alignment.left(lead.d_rel, y_rel);
        }
    }
    let left = inputs
        .projection
        .point(SamplePoint([lead.d_rel, -y_rel - 1.2, z]))?;
    let right = inputs
        .projection
        .point(SamplePoint([lead.d_rel, -y_rel + 1.2, z]))?;
    let x = (left.0[0] + right.0[0]) / 2.0;
    let y = (left.0[1] + right.0[1]) / 2.0;
    let rx = f64::from(inputs.rect.x);
    let ry = f64::from(inputs.rect.y);
    let rw = f64::from(inputs.rect.width);
    let rh = f64::from(inputs.rect.height);
    if !(x >= rx && x <= rx + rw && y >= ry && y <= ry + rh - LeadBar::HEIGHT) {
        return None;
    }
    let info = inputs
        .lead_info
        .then_some(LeadInfo::new(lead.d_rel, lead.v_rel, inputs.metric));
    Some(LeadBarTarget {
        x,
        y,
        width: (right.0[0] - left.0[0]).abs() * 0.8,
        radar: lead.radar,
        track_id: lead.track_id,
        info,
        bounds: Some((rx, ry, rw, rh)),
    })
}

/// Per-frame context passed to [`render_lead_bar`].
pub struct LeadBarFrame<'a> {
    pub started: bool,
    pub started_frame: i64,
    pub longitudinal: bool,
    pub model_frame: i64,
    pub clip_ready: bool,
    pub path: &'a [ModelPoint],
    pub path_height: f64,
    pub projection: &'a Projection,
    pub rect: Rect,
    pub metric: bool,
    pub lead_info: bool,
    pub alignment: Option<RadarDisplayAlignment>,
    pub now: f64,
}

/// Full `_draw_lead_bar` lifecycle: context-change reset, freshness gate,
/// projection and animation draw.
pub fn render_lead_bar(
    bar: &mut LeadBar,
    context: &mut Option<(i64, [f32; 4])>,
    sm: &State,
    frame: &LeadBarFrame<'_>,
    draw: &mut dyn Draw,
) -> Result<(), Error> {
    let current = (
        frame.started_frame,
        [frame.rect.x, frame.rect.y, frame.rect.width, frame.rect.height],
    );
    if *context != Some(current) {
        bar.reset();
        *context = Some(current);
    }
    if !frame.started || !frame.longitudinal {
        bar.reset();
        return Ok(());
    }
    let target = if topic_fresh(sm, "radarState", frame.started_frame, frame.now, Some(0.35))
        && topic_fresh(sm, "modelV2", frame.started_frame, frame.now, Some(0.35))
        && topic_fresh(sm, "liveCalibration", frame.started_frame, frame.now, None)
        && frame.model_frame >= frame.started_frame
        && frame.clip_ready
        && !frame.path.is_empty()
    {
        let lead = messages::radar_state(sm)?.get_lead_one()?;
        let sample = LeadSample {
            status: lead.get_status(),
            d_rel: f64::from(lead.get_d_rel()),
            y_rel: f64::from(lead.get_y_rel()),
            v_rel: f64::from(lead.get_v_rel()),
            radar: lead.get_radar(),
            track_id: lead.get_radar_track_id(),
        };
        project_lead_target(
            sample,
            &ProjectionInputs {
                path: frame.path,
                path_height: frame.path_height,
                projection: frame.projection,
                rect: frame.rect,
                alignment: frame.alignment,
                metric: frame.metric,
                lead_info: frame.lead_info,
            },
        )
    } else {
        None
    };
    bar.draw(draw, target, frame.now)?;
    Ok(())
}

/// Decode `carFingerprint` from serialized `CarParams` bytes (e.g. `CarParamsPersistent`).
pub fn decode_car_fingerprint(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let reader =
        capnp::serialize::read_message(&mut std::io::Cursor::new(bytes), Default::default())
            .ok()?;
    let cp = reader
        .get_root::<openpilot_cereal::car_capnp::car_params::Reader<'_>>()
        .ok()?;
    let fingerprint = cp.get_car_fingerprint().ok()?.to_str().ok()?;
    (!fingerprint.is_empty()).then(|| fingerprint.to_owned())
}

/// `ui_state.py`: `params.get("NewUiLeadInfo", return_default=True)` (default `true`).
pub fn read_lead_info_param(params: &dyn Read) -> Result<bool, Error> {
    match params.bytes("NewUiLeadInfo")? {
        Some(bytes) => Ok(bytes == b"1"),
        None => Ok(openpilot_params::metadata("NewUiLeadInfo")
            .and_then(|item| item.default)
            .is_none_or(|default| default == "1")),
    }
}
