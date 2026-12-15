//! Source: selfdrive/ui/mici/layouts/home.py (MIT).
use crate::{context::Context, paint, params::Read, state::messages};
use chrono::{Datelike, TimeZone};
use openpilot_ui_framework::{
    assets::Texture,
    callback::Callback,
    canvas::Canvas,
    draw::Draw,
    geometry::{Point, Rect},
    text::Font,
    text_layout::{draw_text, float, measure},
    widget::{Frame, RenderResult, Widget, WidgetState},
    Error,
};
struct NetworkIcon {
    wifi: [Texture; 5],
    cell: [Texture; 5],
}
impl NetworkIcon {
    fn new(canvas: &mut Canvas) -> Result<Self, Error> {
        let texture = |canvas: &mut Canvas, name: &str, size| {
            paint::texture(
                canvas,
                &format!("icons_mici/settings/network/{name}.png"),
                size,
            )
        };
        Ok(Self {
            wifi: [
                texture(canvas, "wifi_strength_slash", (50, 44))?,
                texture(canvas, "wifi_strength_none", (50, 37))?,
                texture(canvas, "wifi_strength_low", (50, 37))?,
                texture(canvas, "wifi_strength_medium", (50, 37))?,
                texture(canvas, "wifi_strength_full", (50, 37))?,
            ],
            cell: [
                texture(canvas, "cell_strength_none", (54, 36))?,
                texture(canvas, "cell_strength_low", (54, 36))?,
                texture(canvas, "cell_strength_medium", (54, 36))?,
                texture(canvas, "cell_strength_high", (54, 36))?,
                texture(canvas, "cell_strength_full", (54, 36))?,
            ],
        })
    }
    fn paint(
        &self,
        draw: &mut dyn Draw,
        rect: Rect,
        network: u16,
        strength: u16,
    ) -> Result<(), Error> {
        let strength = if strength > 0 {
            strength.saturating_add(1).min(5)
        } else {
            0
        };
        let texture = match network {
            1 => {
                self.wifi[match strength {
                    0 => 1,
                    2 => 2,
                    3 => 3,
                    4 | 5 => 4,
                    _ => 2,
                }]
            }
            2..=5 => {
                self.cell[match strength {
                    0 => 0,
                    2 => 1,
                    3 => 2,
                    4 => 3,
                    5 => 4,
                    _ => 0,
                }]
            }
            _ => self.wifi[0],
        };
        let y = rect.y + (rect.height - texture.height) / 2.0
            - if texture.id == self.wifi[0].id {
                (self.wifi[0].height - self.wifi[1].height) / 2.0
            } else {
                0.0
            };
        texture.draw(
            draw,
            Point {
                x: rect.x + (rect.width - texture.width) / 2.0,
                y,
            },
            1.0,
            paint::color(255, 255, 255, 229),
        )
    }
}
#[derive(serde::Serialize)]
pub struct Version {
    pub version: String,
    pub date: String,
}
// The Rust launcher writes ISO dates. Older installations store git's Unix timestamp.
fn display_version(version: &str, raw: &str, korean: bool) -> Option<Version> {
    let version = version.split('-').next()?.trim();
    if version.is_empty() {
        return None;
    }
    let raw = raw.trim().trim_matches('\'');
    let date = chrono::DateTime::parse_from_rfc3339(raw)
        .map(|t| t.date_naive())
        .ok()
        .or_else(|| {
            let seconds = raw.split_whitespace().next()?.parse().ok()?;
            chrono::Local
                .timestamp_opt(seconds, 0)
                .single()
                .map(|t| t.date_naive())
        })
        .filter(|t| (1..=9999).contains(&t.year()))
        .map(|t| {
            if korean {
                format!("{}월 {}일", t.month(), t.day())
            } else {
                t.format("%b %d").to_string()
            }
        })
        .unwrap_or_default();
    Some(Version {
        version: version.into(),
        date,
    })
}

// Keep the Latin wordmark sharp in Korean. Its 200px Inter atlas can be
// downsampled instead of enlarging the compact 32px Korean atlas.
fn home_font(text: &str) -> Font {
    if text.is_ascii() {
        Font::SemiBoldRaw
    } else {
        Font::SemiBold
    }
}

// Fit the pair together so that the second part never runs off the panel.
fn row_scale(bounds: Rect, left: Point, right: Point, gap: f64) -> f64 {
    let width = (f64::from(bounds.width) - gap).max(0.0);
    (width / f64::from(left.x + right.x).max(1.0))
        .min(f64::from(bounds.height) / f64::from(left.y.max(right.y)).max(1.0))
        .min(1.0)
}

fn row_positions(
    bounds: Rect,
    left: Point,
    right: Point,
    scale: f64,
    right_font: Font,
) -> (f32, f32) {
    let center = |height: f32| (bounds.y + (bounds.height - height * float(scale)) / 2.0).round();
    let y = center(left.y);
    // Inter's baseline is near 82% of its line box. Hangul fills the box,
    // so a mixed-font date needs optical centering instead of that baseline.
    let other = if right_font == Font::SemiBoldRaw {
        (y + (left.y - right.y) * float(scale) * 0.82).round()
    } else {
        center(right.y)
    };
    (y, other)
}

fn paint_row(
    draw: &mut dyn Draw,
    bounds: Rect,
    left: (&str, f64),
    right: (&str, f64),
    spacing: f64,
    gap: f64,
    gray: u8,
) -> Result<(), Error> {
    let a = measure(draw, home_font(left.0), left.0, left.1, spacing);
    let b = measure(draw, home_font(right.0), right.0, right.1, 0.0);
    let scale = row_scale(bounds, a, b, gap);
    let (y, right_y) = row_positions(bounds, a, b, scale, home_font(right.0));
    draw_text(
        draw,
        home_font(left.0),
        left.0,
        Point { x: bounds.x, y },
        left.1 * scale,
        spacing * scale,
        paint::color(255, 255, 255, 255),
    )?;
    if !right.0.is_empty() {
        let position = Point {
            x: (bounds.x + a.x * float(scale) + float(gap)).round(),
            y: right_y,
        };
        draw_text(
            draw,
            home_font(right.0),
            right.0,
            position,
            right.1 * scale,
            0.0,
            paint::color(gray, gray, gray, 255),
        )?;
    }
    Ok(())
}

pub struct Home {
    pub state: WidgetState,
    context: Context,
    pub last_refresh: f64,
    pub version: Option<Version>,
    pub experimental: bool,
    mouse_down: Option<f64>,
    pub did_long_press: bool,
    pressed_previous: bool,
    carrot_pressed: bool,
    settings: Texture,
    carrot: Texture,
    experimental_icon: Texture,
    mic: Texture,
    network: NetworkIcon,
    pub carrot_rect: Rect,
    pub on_settings: Option<Callback<()>>,
    pub on_carrot_web: Option<Callback<()>>,
}
impl Home {
    pub fn new(context: Context, canvas: &mut Canvas) -> Result<Self, Error> {
        Ok(Self {
            state: WidgetState::default(),
            context,
            last_refresh: 0.0,
            version: None,
            experimental: false,
            mouse_down: None,
            did_long_press: false,
            pressed_previous: false,
            carrot_pressed: false,
            settings: paint::texture(canvas, "icons_mici/settings.png", (48, 48))?,
            carrot: paint::texture(canvas, "icons_mici/settings/device/language.png", (48, 48))?,
            experimental_icon: paint::texture(
                canvas,
                "icons_mici/experimental_mode.png",
                (48, 48),
            )?,
            mic: paint::texture(canvas, "icons_mici/microphone.png", (32, 46))?,
            network: NetworkIcon::new(canvas)?,
            carrot_rect: Rect::default(),
            on_settings: None,
            on_carrot_web: None,
        })
    }
    fn read_version(&self) -> Result<Option<Version>, crate::Error> {
        let version = self.context.params.string("Version")?;
        let raw = self.context.params.string("GitCommitDate")?;
        Ok(display_version(
            &version,
            &raw,
            crate::mici::korean(&self.context),
        ))
    }
    fn refresh_params(&mut self) -> Result<(), crate::Error> {
        self.experimental = self.context.params.boolean("ExperimentalMode")?;
        Ok(())
    }
}
impl Widget for Home {
    fn state(&self) -> &WidgetState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }
    fn show(&mut self, _: &Frame<'_>) {
        let result = (|| -> Result<(), crate::Error> {
            self.version = self.read_version()?;
            self.refresh_params()
        })();
        if let Err(e) = result {
            self.context
                .actions
                .push(crate::context::Action::Failure(e));
        }
    }
    fn update(&mut self, frame: &Frame<'_>, _: &mut dyn Draw) -> Result<(), Error> {
        let pressed = self.state.is_pressed();
        let now = (self.context.now_monotonic)();
        if pressed && !self.pressed_previous {
            self.mouse_down = Some(now);
        } else if !pressed && self.pressed_previous {
            self.mouse_down = None;
            self.did_long_press = false;
        }
        self.pressed_previous = pressed;
        if self
            .mouse_down
            .is_some_and(|start| !self.carrot_pressed && now - start > 0.5)
        {
            if self.context.ui.borrow().slow.has_longitudinal_control {
                self.experimental = !self.experimental;
                self.context
                    .params
                    .put_bool("ExperimentalMode", self.experimental)?;
            }
            self.mouse_down = None;
            self.did_long_press = true;
        }
        if frame.now - self.last_refresh > 5.0 {
            self.version = self.read_version()?;
            self.last_refresh = frame.now;
            self.refresh_params()?;
        }
        Ok(())
    }
    fn mouse_press(
        &mut self,
        position: Point,
        _: &Frame<'_>,
        _: &mut dyn Draw,
    ) -> Result<(), Error> {
        self.carrot_pressed = self.carrot_rect.contains(position);
        Ok(())
    }
    fn mouse_release(
        &mut self,
        position: Point,
        _: &Frame<'_>,
        _: &mut dyn Draw,
    ) -> Result<(), Error> {
        if self.carrot_pressed && self.carrot_rect.contains(position) {
            if let Some(c) = &self.on_carrot_web {
                c.call(());
            }
        } else if !self.did_long_press {
            if let Some(c) = &self.on_settings {
                c.call(());
            }
        }
        self.carrot_pressed = false;
        self.did_long_press = false;
        Ok(())
    }
    fn paint(&mut self, _: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
        let rect = self.state.rect;
        let row = |top, height| Rect {
            x: rect.x + 12.0,
            y: rect.y + top,
            width: rect.width - 24.0,
            height,
        };
        paint_row(
            draw,
            row(3.0, 112.0),
            ("ssikssik", 112.0),
            ("pilot", 68.0),
            -0.013 * 112.0,
            10.0,
            190,
        )?;
        if let Some(version) = &self.version {
            paint_row(
                draw,
                row(120.0, 56.0),
                (&version.version, 44.0),
                (&version.date, 28.0),
                0.0,
                15.0,
                145,
            )?;
        }
        let y = rect.y + rect.height - 48.0;
        let x = rect.x + 8.0;
        self.settings
            .draw(draw, Point { x, y }, 1.0, paint::color(255, 255, 255, 229))?;
        let sm = self.context.messages.borrow();
        let ds = messages::device_state(&sm.state)?;
        self.network.paint(
            draw,
            Rect {
                x: x + 66.0,
                y: y + 2.0,
                width: 54.0,
                height: 44.0,
            },
            ds.get_network_type()
                .map(u16::from)
                .unwrap_or_else(|capnp::NotInSchema(raw)| raw),
            ds.get_network_strength()
                .map(u16::from)
                .unwrap_or_else(|capnp::NotInSchema(raw)| raw),
        )?;
        self.carrot_rect = Rect {
            x: x + 138.0,
            y,
            width: 48.0,
            height: 48.0,
        };
        self.carrot.draw(
            draw,
            Point {
                x: self.carrot_rect.x,
                y,
            },
            1.0,
            paint::color(255, 255, 255, 229),
        )?;
        let mut x = x + 204.0;
        if self.experimental {
            self.experimental_icon.draw(
                draw,
                Point { x, y },
                1.0,
                paint::color(255, 255, 255, 255),
            )?;
            x += 66.0;
        }
        if self.context.ui.borrow().recording_audio {
            self.mic.draw(
                draw,
                Point { x, y: y + 1.0 },
                1.0,
                paint::color(255, 255, 255, 255),
            )?;
        }
        Ok(RenderResult::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_rows_fit_the_compact_panel_with_both_labels_visible() {
        for (left, right, height, gap) in [
            ((476.0, 130.0), (168.0, 79.0), 112.0, 10.0),
            ((390.0, 51.0), (203.0, 46.0), 56.0, 15.0),
            ((340.0, 130.0), (100.0, 79.0), 112.0, 10.0),
        ] {
            let bounds = Rect {
                width: 512.0,
                height,
                ..Rect::default()
            };
            let a = Point {
                x: left.0,
                y: left.1,
            };
            let b = Point {
                x: right.0,
                y: right.1,
            };
            let scale = row_scale(bounds, a, b, gap);
            assert!(scale > 0.0 && scale <= 1.0);
            assert!(scale * f64::from(a.x + b.x) + gap <= 512.0);
            assert!(scale * f64::from(a.y.max(b.y)) <= f64::from(height));
        }
    }

    #[test]
    fn korean_date_is_centered_with_the_inter_version() {
        let bounds = Rect {
            y: 120.0,
            height: 56.0,
            ..Rect::default()
        };
        let version = Point {
            x: 140.0,
            y: 44.0 * 1.16,
        };
        let date = Point {
            x: 150.0,
            y: 28.0 * 1.16,
        };
        for scale in [1.0, 0.85] {
            let (left, right) = row_positions(bounds, version, date, scale, home_font("12월 15일"));
            assert!(
                (left + version.y * float(scale) / 2.0 - right - date.y * float(scale) / 2.0).abs()
                    < 1.0
            );
        }
    }

    #[test]
    fn wordmark_preserves_inter_and_korean_dates_use_the_locale_font() {
        for text in ["ssikssik", "pilot", "0.11.3", "Dec 15"] {
            assert_eq!(home_font(text), Font::SemiBoldRaw);
        }
        assert_eq!(home_font("12월 15일"), Font::SemiBold);
    }

    #[test]
    fn home_release_and_localized_commit_date() {
        let iso = "2026-12-15T00:10:00+09:00";
        let version = display_version("0.11.3-dev", iso, true).unwrap();
        assert_eq!(version.version, "0.11.3");
        assert_eq!(version.date, "12월 15일");
        assert_eq!(
            display_version("0.11.3", iso, false).unwrap().date,
            "Dec 15"
        );
        let noon = chrono::Local
            .with_ymd_and_hms(2026, 2, 3, 12, 0, 0)
            .unwrap();
        let legacy = format!("'{} +0900'", noon.timestamp());
        assert_eq!(
            display_version("0.11.3", &legacy, true).unwrap().date,
            "2월 3일"
        );
        assert!(display_version("", iso, true).is_none());
        assert!(display_version("0.11.3", "invalid", true)
            .unwrap()
            .date
            .is_empty());
    }
}
