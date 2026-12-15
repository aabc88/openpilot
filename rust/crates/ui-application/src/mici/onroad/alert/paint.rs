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
        let height = match alert.alert_type.split('/').next().unwrap_or_default() {
            "preLaneChangeLeft" | "preLaneChangeRight" | "laneChange" => {
                (f64::from(rect.height) * 0.583).round_ties_even()
            }
            "laneChangeBlocked" => (f64::from(rect.height) * 0.833).round_ties_even(),
            _ => f64::from(rect.height).trunc(),
        };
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
    pub(super) fn text(
        &mut self,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
        alert: &Alert,
        layout: &Layout,
    ) -> Result<(), Error> {
        let title = alert
            .text1
            .to_lowercase()
            .replace("calibrating: ", "calibrating:\n");
        let length = title.chars().count();
        let second = length <= 16;
        let mut size = if length <= 12 {
            60.0
        } else if length <= 16 {
            50.0
        } else {
            40.0
        };
        if layout.icon.is_some() {
            size -= 10.0;
        }
        let alignment = if layout.left() {
            Horizontal::Right
        } else {
            Horizontal::Left
        };
        self.title.text = title.into();
        self.title.size = size;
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
            y: float(f64::from(layout.rect.y) - if size >= 70.0 { 11.0 } else { 4.0 }),
            ..layout.rect
        });
        self.title.render(frame, draw)?;
        let subtitle = alert.text2.to_lowercase();
        if (second || alert.size != 1) && !subtitle.is_empty() {
            let y = f64::from(self.title.state.rect.y)
                + self
                    .title
                    .content_height(draw, f64::from(layout.rect.width.trunc()))
                - 4.0;
            self.subtitle.size = if subtitle.chars().count() > 24 {
                32.0
            } else if subtitle.chars().count() > 16 {
                36.0
            } else {
                40.0
            };
            self.subtitle.text = subtitle.into();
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
                y: float(y),
                height: float(f64::from(layout.rect.height) - y),
                ..layout.rect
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
