//! Right-edge swipe-left bookmark gesture from `mici/onroad/augmented_road_view.py:BookmarkIcon`.
//!
//! Mouse-swipe interaction is intentionally disabled to match
//! `origin/main:openpilot/selfdrive/ui/mici/onroad/augmented_road_view.py:94-95`
//! (`BookmarkIcon._handle_mouse_event` returns immediately).
use crate::paint::{self, color};
use openpilot_ui_framework::{
    animation::Bounce,
    assets::Texture,
    canvas::Canvas,
    draw::Draw,
    geometry::{MouseEvent, Point, Rect},
    text_layout::float,
    Error,
};

pub const HIDDEN_OFFSET: f64 = -50.0;

pub struct BookmarkIcon {
    icon: Texture,
    offset: Bounce,
    interacting: bool,
    is_swiping_left: bool,
}

impl BookmarkIcon {
    pub fn new(canvas: &mut Canvas, fps: f64) -> Result<Self, Error> {
        let icon = paint::texture(canvas, "icons_mici/onroad/bookmark.png", (180, 180))?;
        Ok(Self::with_icon(icon, fps))
    }

    pub fn with_icon(icon: Texture, fps: f64) -> Self {
        Self {
            icon,
            offset: Bounce::new(0.0, 0.1, fps, 2.0),
            interacting: false,
            is_swiping_left: false,
        }
    }

    /// Always `false` while bookmark mouse-swipe interaction is disabled.
    pub fn is_swiping_left(&self) -> bool {
        self.is_swiping_left
    }

    /// Consume the interacting flag so a release after a swipe does not fire tap callbacks.
    pub fn interacting(&mut self) -> bool {
        std::mem::replace(&mut self.interacting, false)
    }

    /// Matches `origin/main:mici/onroad/augmented_road_view.py:BookmarkIcon._handle_mouse_event`,
    /// which returns immediately (feature disabled) so pointer gestures never race the root scroller.
    pub fn handle_mouse_event(&mut self, _started: bool, _event: MouseEvent, _now: f64) -> bool {
        false
    }

    pub fn update(&mut self, _now: f64) {
        self.offset.update(HIDDEN_OFFSET);
        if self.offset.position.x < 1e-3 {
            self.interacting = false;
        }
    }

    pub fn draw(&self, rect: Rect, draw: &mut dyn Draw) -> Result<(), Error> {
        if self.offset.position.x > 0.0 {
            let icon_x = f64::from(rect.x) + f64::from(rect.width)
                - self.offset.position.x.round_ties_even();
            let icon_y =
                f64::from(rect.y) + (f64::from(rect.height) - f64::from(self.icon.height)) / 2.0;
            self.icon.draw(
                draw,
                Point {
                    x: float(icon_x),
                    y: float(icon_y),
                },
                1.0,
                color(255, 255, 255, 255),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_ui_framework::{
        draw::{ImageDraw, TextDraw},
        text::{Font, Measure},
    };

    #[derive(Default)]
    struct ImageRecorder {
        drawn: Vec<ImageDraw>,
    }
    impl Measure for ImageRecorder {
        fn measure(&self, _: Font, _: &str, size: f32, _: f32) -> Point {
            Point { x: size, y: size }
        }
    }
    impl Draw for ImageRecorder {
        fn text(&mut self, _: TextDraw<'_>) -> Result<(), Error> {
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
        fn image(&mut self, image: ImageDraw) -> Result<(), Error> {
            self.drawn.push(image);
            Ok(())
        }
    }

    fn icon() -> Texture {
        Texture {
            id: 7,
            width: 180.0,
            height: 180.0,
        }
    }

    fn viewport() -> Rect {
        Rect {
            x: 0.0,
            y: 0.0,
            width: 536.0,
            height: 240.0,
        }
    }

    fn event(x: f32, pressed: bool, down: bool, released: bool, time: f64) -> MouseEvent {
        MouseEvent {
            pos: Point { x, y: 120.0 },
            slot: 0,
            pressed,
            down,
            released,
            time,
        }
    }

    #[test]
    fn mouse_swipe_interaction_is_disabled_matching_origin_main() {
        let mut bookmark = BookmarkIcon::with_icon(icon(), 60.0);

        // Offroad swipe left does nothing.
        assert!(!bookmark.handle_mouse_event(false, event(500.0, true, true, false, 1.0), 1.0));
        assert!(!bookmark.handle_mouse_event(false, event(400.0, false, true, false, 1.1), 1.1));
        assert!(!bookmark.is_swiping_left());
        assert!(!bookmark.interacting());
        assert!(!bookmark.handle_mouse_event(false, event(400.0, false, false, true, 1.2), 1.2));

        // Onroad swipe right (to return home): never blocks or triggers.
        assert!(!bookmark.handle_mouse_event(true, event(200.0, true, true, false, 2.0), 2.0));
        assert!(!bookmark.handle_mouse_event(true, event(320.0, false, true, false, 2.1), 2.1));
        assert!(!bookmark.is_swiping_left());
        assert!(!bookmark.interacting());
        assert!(!bookmark.handle_mouse_event(true, event(320.0, false, false, true, 2.2), 2.2));

        // Onroad swipe left past old peek threshold stays disabled (returns immediately on origin/main).
        assert!(!bookmark.handle_mouse_event(true, event(520.0, true, true, false, 3.0), 3.0));
        assert!(!bookmark.handle_mouse_event(true, event(420.0, false, true, false, 3.05), 3.05));
        assert!(!bookmark.is_swiping_left());
        assert!(!bookmark.interacting());
        assert!(!bookmark.handle_mouse_event(true, event(420.0, false, false, true, 3.1), 3.1));
        assert!(!bookmark.is_swiping_left());
        assert!(!bookmark.interacting());

        for step in 0..10 {
            bookmark.update(3.1 + f64::from(step) / 60.0);
        }
        let mut draw = ImageRecorder::default();
        bookmark.draw(viewport(), &mut draw).unwrap();
        assert!(draw.drawn.is_empty());
    }
}
