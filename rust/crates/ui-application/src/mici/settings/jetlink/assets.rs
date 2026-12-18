//! Shared texture bundle for Jetlink compact settings pages.
use crate::{mici::widgets::big_button::BigButton, paint};
use openpilot_ui_framework::{assets::Texture, canvas::Canvas, Error};

#[derive(Clone, Copy)]
pub(crate) struct JetlinkAssets {
    pub button_normal: Texture,
    pub button_pressed: Texture,
    pub button_disabled: Texture,
    pub pill_disabled: Texture,
    pub pill_enabled: Texture,
    pub scroll_indicator: Texture,
    pub fps: f64,
}

impl JetlinkAssets {
    pub fn load(canvas: &mut Canvas) -> Result<Self, Error> {
        let fps = canvas.target_fps();
        Ok(Self {
            button_normal: paint::texture(
                canvas,
                "icons_mici/buttons/button_rectangle.png",
                (402, 180),
            )?,
            button_pressed: paint::texture(
                canvas,
                "icons_mici/buttons/button_rectangle_pressed.png",
                (402, 180),
            )?,
            button_disabled: paint::texture(
                canvas,
                "icons_mici/buttons/button_rectangle_disabled.png",
                (402, 180),
            )?,
            pill_disabled: paint::texture(
                canvas,
                "icons_mici/buttons/toggle_pill_disabled.png",
                (84, 66),
            )?,
            pill_enabled: paint::texture(
                canvas,
                "icons_mici/buttons/toggle_pill_enabled.png",
                (84, 66),
            )?,
            scroll_indicator: paint::texture(
                canvas,
                "icons_mici/settings/horizontal_scroll_indicator.png",
                (96, 48),
            )?,
            fps,
        })
    }

    #[cfg(test)]
    pub fn dummy() -> Self {
        Self {
            button_normal: Texture {
                id: 1,
                width: 402.0,
                height: 180.0,
            },
            button_pressed: Texture {
                id: 2,
                width: 402.0,
                height: 180.0,
            },
            button_disabled: Texture {
                id: 3,
                width: 402.0,
                height: 180.0,
            },
            pill_disabled: Texture {
                id: 4,
                width: 84.0,
                height: 66.0,
            },
            pill_enabled: Texture {
                id: 5,
                width: 84.0,
                height: 66.0,
            },
            scroll_indicator: Texture {
                id: 6,
                width: 96.0,
                height: 48.0,
            },
            fps: 60.0,
        }
    }

    pub fn get(&self, path: &str, size: (i32, i32)) -> Result<Texture, Error> {
        match (path, size) {
            ("icons_mici/buttons/button_rectangle.png", (402, 180)) => Ok(self.button_normal),
            ("icons_mici/buttons/button_rectangle_pressed.png", (402, 180)) => {
                Ok(self.button_pressed)
            }
            ("icons_mici/buttons/button_rectangle_disabled.png", (402, 180)) => {
                Ok(self.button_disabled)
            }
            ("icons_mici/buttons/toggle_pill_disabled.png", (84, 66)) => Ok(self.pill_disabled),
            ("icons_mici/buttons/toggle_pill_enabled.png", (84, 66)) => Ok(self.pill_enabled),
            ("icons_mici/settings/horizontal_scroll_indicator.png", (96, 48)) => {
                Ok(self.scroll_indicator)
            }
            _ => Err(Error::Contract("jetlink asset was not loaded")),
        }
    }

    pub fn button(&self, text: &str) -> Result<BigButton, Error> {
        BigButton::new(text, self.fps, |path, size| self.get(path, size))
    }
}
