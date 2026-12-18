use crate::{
    config::Config,
    draw::{self, Draw, TextDraw},
    geometry::{Point, Rect},
    text::{self, Font, Measure},
    Error,
};
#[derive(Debug, serde::Serialize)]
pub struct Spinner {
    pub rotation: f64,
    pub progress: Option<u8>,
    pub status: String,
    pub lines: Vec<String>,
    #[serde(skip)]
    pub build_ui: bool,
}
impl Default for Spinner {
    fn default() -> Self {
        Self::new(true)
    }
}
impl Spinner {
    pub fn new(build_ui: bool) -> Self {
        Self {
            rotation: 0.0,
            progress: None,
            status: String::new(),
            lines: Vec::new(),
            build_ui,
        }
    }
    pub fn icon_prefix(&self) -> &'static str {
        if self.build_ui {
            "images/spinner_"
        } else {
            "img_spinner_"
        }
    }
    pub fn set_text(
        &mut self,
        text: &str,
        config: Config,
        measure: &impl Measure,
    ) -> Result<(), Error> {
        let text = text::trim(text);
        if !text.is_empty() && text.chars().all(crate::digits::is_digit) {
            if text.chars().count() > 4300 {
                return Err(Error::Integer);
            }
            let mut value = 0_u16;
            for digit in text.chars() {
                let digit = crate::digits::decimal(digit).ok_or(Error::Integer)?;
                value = (value * 10 + u16::from(digit)).min(101);
            }
            self.progress = Some(u8::try_from(value.min(100)).map_err(|_| Error::Integer)?);
            self.lines.clear();
        } else {
            if self.build_ui {
                self.progress = None;
            } else {
                self.status = text.into();
            }
            if self.progress.is_none() {
                let tokens = config.spinner();
                self.lines = text::wrap(
                    text,
                    config.scaled_font(tokens.font),
                    config.width() - tokens.margin,
                    measure,
                );
            }
        }
        Ok(())
    }
    pub fn render(
        &mut self,
        config: Config,
        ip: &str,
        dt: f32,
        draw: &mut impl Draw,
    ) -> Result<(), Error> {
        let t = config.spinner();
        let width = config.width();
        let height = config.height();

        if !self.build_ui {
            let ip_size = draw.measure(Font::Pretendard, ip, config.scaled_font(t.ip_font), 0.0);
            draw.text(TextDraw {
                font: Font::Pretendard,
                text: ip,
                position: Point {
                    x: (width / 2.0 - ip_size.x / 2.0).round_ties_even(),
                    y: t.ip_top,
                },
                size: config.scaled_font(t.ip_font),
                spacing: 0.0,
                color: draw::IP,
            })?;
        }
        let (spacing, center_y) = if self.lines.is_empty() {
            (t.center_gap, height / 2.0)
        } else {
            let total =
                t.texture + t.wrapped_gap + crate::number::float(self.lines.len()) * t.line_height;
            (t.wrapped_gap, (height - total) / 2.0 + t.texture / 2.0)
        };
        let y = center_y + t.texture / 2.0 + spacing;
        let center = Point {
            x: width / 2.0,
            y: center_y,
        };
        self.rotation = (self.rotation + 360.0 * f64::from(dt)) % 360.0;
        draw.texture(
            true,
            Rect {
                x: center.x,
                y: center.y,
                width: t.texture,
                height: t.texture,
            },
            Point {
                x: t.texture / 2.0,
                y: t.texture / 2.0,
            },
            crate::number::float(self.rotation),
        )?;
        draw.texture(
            false,
            Rect {
                x: center.x - t.texture / 2.0,
                y: center.y - t.texture / 2.0,
                width: t.texture,
                height: t.texture,
            },
            Point::default(),
            0.0,
        )?;
        if let Some(progress) = self.progress {
            let mut bar = Rect {
                x: center.x - t.bar_width / 2.0,
                y,
                width: t.bar_width,
                height: t.bar_height,
            };
            draw.rounded(bar, 1.0, draw::DARKGRAY)?;
            bar.width *= f32::from(progress) / 100.0;
            draw.rounded(bar, 1.0, draw::WHITE)?;
            if !self.status.is_empty() {
                let status = text::fit_single_line(
                    &self.status,
                    config.scaled_font(t.status_font),
                    width - t.margin,
                    draw,
                );
                let size = draw.measure(
                    Font::Pretendard,
                    &status,
                    config.scaled_font(t.status_font),
                    0.0,
                );
                draw.text(TextDraw {
                    font: Font::Pretendard,
                    text: &status,
                    position: Point {
                        x: (center.x - size.x / 2.0).round_ties_even(),
                        y: y - t.status_gap - size.y,
                    },
                    size: config.scaled_font(t.status_font),
                    spacing: 0.0,
                    color: draw::LIGHTGRAY,
                })?;
            }
        } else {
            for (index, line) in self.lines.iter().enumerate() {
                let size = draw.measure(Font::Normal, line, config.scaled_font(t.font), 0.0);
                draw.text(TextDraw {
                    font: Font::Normal,
                    text: line,
                    position: Point {
                        x: center.x - size.x / 2.0,
                        y: y + crate::number::float(index) * t.line_height,
                    },
                    size: config.scaled_font(t.font),
                    spacing: 0.0,
                    color: draw::WHITE,
                })?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockDraw {
        texts: Vec<String>,
    }
    impl Measure for MockDraw {
        fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
            Point {
                x: 0.5 * size * text.chars().count() as f32,
                y: size,
            }
        }
    }
    impl Draw for MockDraw {
        fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
            self.texts.push(text.text.to_owned());
            Ok(())
        }
        fn rounded(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn border(&mut self, _: Rect, _: f32, _: u32) -> Result<(), Error> {
            Ok(())
        }
        fn texture(&mut self, _: bool, _: Rect, _: Point, _: f32) -> Result<(), Error> {
            Ok(())
        }
        fn scissor(&mut self, _: Option<Rect>) -> Result<(), Error> {
            Ok(())
        }
    }

    fn config() -> Config {
        Config {
            big: false,
            large_viewport: false,
            pc: false,
            mici: true,
            scale: 1.0,
        }
    }

    #[test]
    fn default_spinner_uses_stock_comma_ui_resets_progress_on_text_and_hides_recovery_ip() {
        let cfg = config();
        let mut draw = MockDraw::default();
        let mut build = Spinner::default();
        assert_eq!(build.icon_prefix(), "images/spinner_");

        build.set_text("42", cfg, &draw).unwrap();
        assert_eq!(build.progress, Some(42));
        build.set_text("compiling...", cfg, &draw).unwrap();
        assert_eq!(build.progress, None);
        assert!(build.status.is_empty());
        assert_eq!(build.lines, vec!["compiling..."]);

        build.render(cfg, "192.168.0.1:6999", 0.016, &mut draw).unwrap();
        assert!(!draw.texts.iter().any(|t| t.contains("192.168.0.1")));
        assert!(draw.texts.iter().any(|t| t == "compiling..."));
    }

    #[test]
    fn legacy_non_build_mode_keeps_progress_updates_status_and_draws_recovery_ip() {
        let cfg = config();
        let mut draw = MockDraw::default();
        let mut normal = Spinner::new(false);
        assert_eq!(normal.icon_prefix(), "img_spinner_");

        normal.set_text("42", cfg, &draw).unwrap();
        assert_eq!(normal.progress, Some(42));
        normal.set_text("downloading...", cfg, &draw).unwrap();
        assert_eq!(normal.progress, Some(42));
        assert_eq!(normal.status, "downloading...");
        assert!(normal.lines.is_empty());

        normal.render(cfg, "192.168.0.1:6999", 0.016, &mut draw).unwrap();
        assert!(draw.texts.iter().any(|t| t == "192.168.0.1:6999"));
        assert!(draw.texts.iter().any(|t| t == "downloading..."));
    }
}
