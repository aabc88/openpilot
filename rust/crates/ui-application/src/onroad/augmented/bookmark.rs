//! Right-edge swipe-left bookmark gesture from `mici/onroad/augmented_road_view.py:BookmarkIcon`.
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

pub const PEEK_THRESHOLD: f64 = 50.0;
pub const FULL_VISIBLE_OFFSET: f64 = 200.0;
pub const HIDDEN_OFFSET: f64 = -50.0;
pub const TRIGGERED_DURATION: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookmarkState {
    Hidden,
    Dragging,
    Triggered,
}

pub struct BookmarkIcon {
    icon: Texture,
    offset: Bounce,
    interacting: bool,
    state: BookmarkState,
    swipe_start_x: f64,
    swipe_current_x: f64,
    is_swiping: bool,
    is_swiping_left: bool,
    triggered_time: f64,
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
            state: BookmarkState::Hidden,
            swipe_start_x: 0.0,
            swipe_current_x: 0.0,
            is_swiping: false,
            is_swiping_left: false,
            triggered_time: 0.0,
        }
    }

    /// Check if currently swiping left (used by root scroller to disable horizontal scroll).
    pub fn is_swiping_left(&self) -> bool {
        self.is_swiping_left
    }

    /// Consume the interacting flag so a release after a swipe does not fire tap callbacks.
    pub fn interacting(&mut self) -> bool {
        std::mem::replace(&mut self.interacting, false)
    }

    /// Process a pointer event. Returns `true` when the swipe-left gesture completes
    /// past `PEEK_THRESHOLD` and should emit `Action::Bookmark`.
    pub fn handle_mouse_event(&mut self, started: bool, event: MouseEvent, now: f64) -> bool {
        if !started {
            self.is_swiping = false;
            self.is_swiping_left = false;
            if self.state == BookmarkState::Dragging {
                self.state = BookmarkState::Hidden;
            }
            return false;
        }
        if event.pressed {
            self.swipe_start_x = f64::from(event.pos.x);
            self.swipe_current_x = f64::from(event.pos.x);
            self.is_swiping = true;
            self.is_swiping_left = false;
            self.state = BookmarkState::Dragging;
            false
        } else if event.down && self.is_swiping {
            self.swipe_current_x = f64::from(event.pos.x);
            let swipe_offset = self.swipe_start_x - self.swipe_current_x;
            self.is_swiping_left = swipe_offset > 0.0;
            if self.is_swiping_left {
                self.interacting = true;
            }
            false
        } else if event.released && self.is_swiping {
            self.swipe_current_x = f64::from(event.pos.x);
            let swipe_distance = self.swipe_start_x - self.swipe_current_x;
            let triggered = if swipe_distance > PEEK_THRESHOLD {
                self.state = BookmarkState::Triggered;
                self.triggered_time = now;
                true
            } else {
                self.state = BookmarkState::Hidden;
                false
            };
            self.is_swiping = false;
            self.is_swiping_left = false;
            triggered
        } else {
            false
        }
    }

    pub fn update(&mut self, now: f64) {
        match self.state {
            BookmarkState::Dragging => {
                let swipe_offset =
                    (self.swipe_start_x - self.swipe_current_x).min(FULL_VISIBLE_OFFSET + 50.0);
                self.offset.update(swipe_offset);
            }
            BookmarkState::Triggered => {
                self.offset.update(FULL_VISIBLE_OFFSET);
                if now - self.triggered_time >= TRIGGERED_DURATION {
                    self.state = BookmarkState::Hidden;
                }
            }
            BookmarkState::Hidden => {
                self.offset.update(HIDDEN_OFFSET);
                if self.offset.position.x < 1e-3 {
                    self.interacting = false;
                }
            }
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
    fn offroad_ignores_swipe_left_and_right_swipe_never_sets_swiping_left() {
        let mut bookmark = BookmarkIcon::with_icon(icon(), 60.0);
        assert!(!bookmark.handle_mouse_event(false, event(500.0, true, true, false, 1.0), 1.0));
        assert!(!bookmark.handle_mouse_event(false, event(400.0, false, true, false, 1.1), 1.1));
        assert!(!bookmark.is_swiping_left());
        assert!(!bookmark.handle_mouse_event(false, event(400.0, false, false, true, 1.2), 1.2));

        // Onroad swipe right (to return home): is_swiping_left stays false, no bookmark fired.
        assert!(!bookmark.handle_mouse_event(true, event(200.0, true, true, false, 2.0), 2.0));
        assert!(!bookmark.handle_mouse_event(true, event(320.0, false, true, false, 2.1), 2.1));
        assert!(!bookmark.is_swiping_left());
        assert!(!bookmark.interacting());
        assert!(!bookmark.handle_mouse_event(true, event(320.0, false, false, true, 2.2), 2.2));
    }

    #[test]
    fn left_swipe_past_threshold_triggers_bookmark_renders_icon_and_hides_after_duration() {
        let mut bookmark = BookmarkIcon::with_icon(icon(), 60.0);
        // Short swipe <= 50px cancels back to Hidden.
        assert!(!bookmark.handle_mouse_event(true, event(500.0, true, true, false, 1.0), 1.0));
        assert!(!bookmark.handle_mouse_event(true, event(460.0, false, true, false, 1.1), 1.1));
        assert!(bookmark.is_swiping_left());
        assert!(bookmark.interacting());
        assert!(!bookmark.handle_mouse_event(true, event(460.0, false, false, true, 1.2), 1.2));
        assert!(!bookmark.is_swiping_left());
        assert_eq!(bookmark.state, BookmarkState::Hidden);

        // Swipe left > 50px triggers bookmark on release.
        assert!(!bookmark.handle_mouse_event(true, event(520.0, true, true, false, 2.0), 2.0));
        assert!(!bookmark.handle_mouse_event(true, event(420.0, false, true, false, 2.05), 2.05));
        assert!(bookmark.is_swiping_left());
        assert!(bookmark.handle_mouse_event(true, event(420.0, false, false, true, 2.1), 2.1));
        assert!(!bookmark.is_swiping_left());
        assert!(bookmark.interacting());
        assert_eq!(bookmark.state, BookmarkState::Triggered);

        // Animating while triggered draws bookmark icon on right edge, vertically centered.
        for step in 0..10 {
            bookmark.update(2.1 + f64::from(step) / 60.0);
        }
        let mut draw = ImageRecorder::default();
        bookmark.draw(viewport(), &mut draw).unwrap();
        assert_eq!(draw.drawn.len(), 1);
        assert_eq!(draw.drawn[0].id, 7);
        assert_eq!(draw.drawn[0].destination.y, 30.0);
        assert!(draw.drawn[0].destination.x < 536.0);

        // After 1.5s, transitions back to Hidden.
        bookmark.update(3.6);
        assert_eq!(bookmark.state, BookmarkState::Hidden);
    }
}
