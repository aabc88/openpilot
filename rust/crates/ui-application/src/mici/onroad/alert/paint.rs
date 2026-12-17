use super::{icons::Layout, Alerts};
use crate::{onroad::alert::Alert, paint::color};
use num_traits::ToPrimitive;
use openpilot_ui_framework::{
    assets::Texture,
    draw::Draw,
    geometry::Rect,
    text::Font,
    text_layout::{float, Horizontal, Vertical},
    unified_label::UnifiedLabel,
    widget::{Frame, Widget},
    Error,
};
use std::{collections::HashMap, sync::OnceLock};

const OVERRIDES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../openpilot/selfdrive/ui/mici/mici_event_alert_overrides.json"
));

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TextLayoutKey {
    title: String,
    subtitle: String,
    title_size: i32,
    subtitle_size: i32,
    width: i32,
    height: i32,
}

fn event_type_json_name(event_type: &str) -> Option<&'static str> {
    Some(match event_type {
        "enable" => "ENABLE",
        "preEnable" => "PRE_ENABLE",
        "overrideLateral" => "OVERRIDE_LATERAL",
        "overrideLongitudinal" => "OVERRIDE_LONGITUDINAL",
        "noEntry" => "NO_ENTRY",
        "warning" => "WARNING",
        "userDisable" => "USER_DISABLE",
        "softDisable" => "SOFT_DISABLE",
        "immediateDisable" => "IMMEDIATE_DISABLE",
        "permanent" => "PERMANENT",
        _ => return None,
    })
}

fn legacy_dm_key(event_name: &str, event_type: &str) -> Option<(&'static str, &'static str)> {
    if event_type != "permanent" {
        return None;
    }
    Some(match event_name {
        "driverDistracted1" => ("preDriverDistracted", "WARNING"),
        "driverDistracted2" => ("promptDriverDistracted", "WARNING"),
        "driverDistracted3" => ("driverDistracted", "WARNING"),
        "driverUnresponsive1" => ("preDriverUnresponsive", "WARNING"),
        "driverUnresponsive2" => ("promptDriverUnresponsive", "WARNING"),
        "driverUnresponsive3" => ("driverUnresponsive", "WARNING"),
        _ => return None,
    })
}

fn font_overrides() -> &'static HashMap<String, (Option<i32>, Option<i32>)> {
    static CACHE: OnceLock<HashMap<String, (Option<i32>, Option<i32>)>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(OVERRIDES_JSON) else {
            return HashMap::new();
        };
        if doc.get("schema").and_then(serde_json::Value::as_i64) != Some(1) {
            return HashMap::new();
        }
        let Some(events) = doc.get("events").and_then(serde_json::Value::as_object) else {
            return HashMap::new();
        };
        let font_px = |entry: &serde_json::Map<String, serde_json::Value>, key: &str| {
            entry
                .get(key)
                .and_then(serde_json::Value::as_i64)
                .filter(|&v| v > 0 && v <= 200)
                .map(|v| v as i32)
        };
        events
            .iter()
            .filter_map(|(k, v)| {
                let obj = v.as_object()?;
                if obj.get("source").and_then(serde_json::Value::as_str) != Some("EVENTS") {
                    return None;
                }
                Some((
                    k.clone(),
                    (font_px(obj, "titleFontPx"), font_px(obj, "subtitleFontPx")),
                ))
            })
            .collect()
    })
}

pub(super) fn font_sizes(
    event_name: &str,
    event_type: &str,
    title: &str,
    subtitle: &str,
    has_icon: bool,
) -> (i32, i32) {
    let overrides = font_overrides();
    let entry = event_type_json_name(event_type).and_then(|kind| {
        overrides
            .get(&format!("EVENTS.{event_name}.{kind}"))
            .or_else(|| {
                let (legacy_name, legacy_kind) = legacy_dm_key(event_name, event_type)?;
                overrides.get(&format!("EVENTS.{legacy_name}.{legacy_kind}"))
            })
            .copied()
    });
    let title_len = title.chars().count();
    let title_size = entry.and_then(|(t, _)| t).unwrap_or_else(|| {
        let base = if title_len <= 12 {
            82
        } else if title_len <= 16 {
            70
        } else {
            54
        };
        base - if has_icon { 10 } else { 0 }
    });
    let subtitle_size = entry.and_then(|(_, s)| s).unwrap_or_else(|| {
        if subtitle.chars().count() > 18 {
            36
        } else {
            40
        }
    });
    (title_size, subtitle_size)
}

pub(super) fn background_height(alert_type: &str, rect_height: f32) -> f64 {
    match alert_type.split('/').next().unwrap_or_default() {
        "preLaneChangeLeft"
        | "preLaneChangeRight"
        | "laneChange"
        | "autoOvertake"
        | "autoOvertakeReturn"
        | "keepRightLane"
        | "clampSteerActive" => (f64::from(rect_height) * 0.583).round_ties_even(),
        "laneChangeBlocked" | "laneChangeFastCar" => {
            (f64::from(rect_height) * 0.833).round_ties_even()
        }
        _ => f64::from(rect_height).trunc(),
    }
}
impl Alerts {
    pub(super) fn background(&self, draw: &mut dyn Draw, alert: &Alert) -> Result<(), Error> {
        let (r, g, b) = match alert.status {
            1 => (255, 115, 0),
            2 => (255, 0, 21),
            _ => (0, 0, 0),
        };
        let solid = color(
            r,
            g,
            b,
            (255.0 * 0.90 * self.alpha.x)
                .to_u8()
                .ok_or(Error::Contract("invalid alert background opacity"))?,
        );
        let clear = color(r, g, b, 0);
        let rect = self.state.rect;
        let height = background_height(&alert.alert_type, rect.height);
        let fill = (height * 0.2).round_ties_even();
        draw.rounded(
            Rect {
                x: rect.x.trunc(),
                y: rect.y.trunc(),
                width: rect.width.trunc(),
                height: float(fill),
            },
            0.0,
            solid,
        )?;
        draw.gradient(
            Rect {
                x: rect.x.trunc(),
                y: float((f64::from(rect.y) + fill).trunc()),
                width: rect.width.trunc(),
                height: float((height - fill).trunc()),
            },
            [solid, clear, clear, solid],
        )
    }
    fn fit_text(&mut self, draw: &dyn Draw, key: &TextLayoutKey) -> (f64, f64) {
        if let Some((cached, heights)) = &self.text_layout_cache {
            if cached == key {
                return *heights;
            }
        }
        self.title.text = key.title.clone().into();
        self.subtitle.text = key.subtitle.clone().into();
        let width = f64::from(key.width);
        let height = f64::from(key.height);
        let mut measure = |percent: i32| {
            self.title.size = f64::from((key.title_size * percent / 100).max(1));
            self.subtitle.size = f64::from((key.subtitle_size * percent / 100).max(1));
            let h1 = if key.title.is_empty() {
                0.0
            } else {
                self.title.content_height(draw, width)
            };
            let h2 = if key.subtitle.is_empty() {
                0.0
            } else {
                self.subtitle.content_height(draw, width)
            };
            (h1, h2)
        };
        let (mut title_height, mut subtitle_height) = measure(100);
        let gap = if key.subtitle.is_empty() { 0.0 } else { 4.0 };
        if title_height + subtitle_height + gap > height {
            let (mut low, mut high, mut best) = (1, 99, 1);
            while low <= high {
                let percent = (low + high) / 2;
                let (h1, h2) = measure(percent);
                if h1 + h2 + gap <= height {
                    best = percent;
                    low = percent + 1;
                } else {
                    high = percent - 1;
                }
            }
            (title_height, subtitle_height) = measure(best);
        }
        self.text_layout_cache = Some((key.clone(), (title_height, subtitle_height)));
        (title_height, subtitle_height)
    }

    pub(super) fn text(
        &mut self,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
        alert: &Alert,
        layout: &Layout,
    ) -> Result<(), Error> {
        let (event_name, event_type) = alert
            .alert_type
            .split_once('/')
            .unwrap_or((alert.alert_type.as_str(), ""));
        let (title_size, subtitle_size) = font_sizes(
            event_name,
            event_type,
            &alert.text1,
            &alert.text2,
            layout.icon.is_some(),
        );
        let width = (layout.rect.width.trunc() as i32).max(1);
        let height = (layout.rect.height.trunc() as i32 - 16).max(1);
        let key = TextLayoutKey {
            title: alert.text1.clone(),
            subtitle: alert.text2.clone(),
            title_size,
            subtitle_size,
            width,
            height,
        };
        let (title_height, subtitle_height) = self.fit_text(draw, &key);
        let alignment = if layout.left() {
            Horizontal::Right
        } else {
            Horizontal::Left
        };
        let top = f64::from(layout.rect.y) + 4.0;
        if title_height > 0.0 {
            self.title.horizontal = alignment;
            self.title.color = color(
                255,
                255,
                255,
                (255.0 * 0.9 * self.alpha.x)
                    .to_u8()
                    .ok_or(Error::Contract("invalid alert text opacity"))?,
            );
            self.title.set_rect(Rect {
                x: layout.rect.x,
                y: float(top),
                width: float(f64::from(width)),
                height: float(title_height),
            });
            self.title.render(frame, draw)?;
        }
        if subtitle_height > 0.0 {
            self.subtitle.horizontal = alignment;
            self.subtitle.color = color(
                255,
                255,
                255,
                (255.0 * 0.65 * self.alpha.x)
                    .to_u8()
                    .ok_or(Error::Contract("invalid alert subtitle opacity"))?,
            );
            self.subtitle.set_rect(Rect {
                x: layout.rect.x,
                y: float(top + title_height + 4.0),
                width: float(f64::from(width)),
                height: float(subtitle_height),
            });
            self.subtitle.render(frame, draw)?;
        }
        Ok(())
    }
}

pub(super) struct TimerRenderer {
    icons: [Texture; 2],
    label: UnifiedLabel,
}

impl TimerRenderer {
    pub(super) fn new(icons: [Texture; 2]) -> Self {
        let mut label = UnifiedLabel::new("");
        label.font = Font::Display;
        label.vertical = Vertical::Middle;
        label.elide = false;
        Self { icons, label }
    }

    pub(super) fn draw(
        &mut self,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
        timer: super::status_timers::Display,
        rect: Rect,
        top: f64,
        alpha: f64,
    ) -> Result<(), Error> {
        use super::status_timers::Kind;
        use openpilot_ui_framework::{geometry::Point, text_layout::measure};

        let icon = self.icons[usize::from(timer.kind == Kind::Hold)];
        let text = timer.text();
        let measured = measure(draw, Font::Display, &text, 62., 0.);
        // Leave the two 64px blind-spot strips clear even for very long stops.
        let available = (f64::from(rect.width - icon.width) - 18. - 128.).max(1.);
        let size = (62. * available / f64::from(measured.x).max(1.))
            .trunc()
            .clamp(1., 62.);
        let measured = measure(draw, Font::Display, &text, size, 0.);
        let x = f64::from(rect.x) + (f64::from(rect.width - icon.width - measured.x) - 18.) / 2.;
        let y = top + f64::from(rect.height) / 2.;
        let alpha = alpha.clamp(0., 1.);
        let opacity = |value: f64| (value * alpha).round_ties_even() as u8;

        if timer.kind == Kind::Hold {
            let center = color(0, 0, 0, opacity(170.));
            let half = (rect.height / 2.).trunc().min(75.);
            let band = Rect {
                x: rect.x.trunc(),
                y: float(y).trunc(),
                width: rect.width.trunc(),
                height: half,
            };
            draw.gradient(
                Rect {
                    y: (float(y) - half).trunc(),
                    ..band
                },
                [0, center, center, 0],
            )?;
            draw.gradient(band, [center, 0, 0, center])?;
        }
        icon.draw(
            draw,
            Point {
                x: float(x),
                y: float(y) - icon.height / 2.,
            },
            1.,
            color(255, 255, 255, opacity(255.)),
        )?;
        self.label.text = text.into();
        self.label.size = size;
        self.label.color = color(255, 255, 255, opacity(255. * 0.9));
        self.label.set_rect(Rect {
            x: float(x) + icon.width + 18.,
            y: float(y) - measured.y / 2.,
            width: measured.x + 2.,
            height: measured.y,
        });
        self.label.render(frame, draw)?;
        Ok(())
    }
}
