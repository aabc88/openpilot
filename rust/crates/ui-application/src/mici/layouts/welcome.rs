//! Offroad welcome & 10-minute post-drive trip summary surface.
//! Port of `openpilot/selfdrive/ui/mici/layouts/welcome.py` (MIT).
use crate::{offroad_presentation::TripSummary, paint};
use openpilot_ui_framework::{
    callback::Callback,
    draw::{Draw, WHITE},
    geometry::{Point, Rect},
    text::Font,
    text_layout::{self, Horizontal, Vertical},
    unified_label::UnifiedLabel,
    widget::{Frame, RenderResult, Widget, WidgetState},
    Error,
};
use std::{cell::RefCell, rc::Rc};

const GRAY: u32 = paint::color(130, 130, 130, 255);

pub struct Welcome {
    state: WidgetState,
    trip: Rc<RefCell<TripSummary>>,
    pub on_settings: Option<Callback<()>>,
    greeting: UnifiedLabel,
    message: UnifiedLabel,
    title: UnifiedLabel,
    distance: UnifiedLabel,
    duration: UnifiedLabel,
}

impl Welcome {
    pub fn new(trip: Rc<RefCell<TripSummary>>) -> Self {
        let make = |text: &str, size: f64, color: u32| {
            let mut label = UnifiedLabel::new(text);
            label.size = size;
            label.font = Font::Display;
            label.color = color;
            label.horizontal = Horizontal::Center;
            label.vertical = Vertical::Middle;
            label.wrap = false;
            label
        };
        Self {
            state: WidgetState::default(),
            trip,
            on_settings: None,
            greeting: make("안녕하세요!", 72.0, WHITE),
            message: make("안전한 주행 되세요", 40.0, GRAY),
            title: make("수고하셨습니다", 42.0, paint::color(255, 255, 255, 215)),
            distance: make("", 52.0, WHITE),
            duration: make("", 52.0, WHITE),
        }
    }

    fn render_value(
        label: &mut UnifiedLabel,
        text: &str,
        rect: Rect,
        frame: &Frame<'_>,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let width = f64::from(text_layout::measure(draw, Font::Display, text, 52.0, 0.0).x);
        let scaled = (52.0 * (f64::from(rect.width) - 16.0) / width.max(1.0)).trunc();
        label.size = 52.0_f64.min(scaled).max(1.0);
        label.text = text.to_owned().into();
        label.set_rect(rect);
        label.render(frame, draw)?;
        Ok(())
    }
}

impl Widget for Welcome {
    fn state(&self) -> &WidgetState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut WidgetState {
        &mut self.state
    }

    fn mouse_release(
        &mut self,
        _: Point,
        frame: &Frame<'_>,
        _: &mut dyn Draw,
    ) -> Result<(), Error> {
        self.state.release(frame.now);
        if let Some(callback) = &self.on_settings {
            callback.call(());
        }
        Ok(())
    }

    fn paint(&mut self, frame: &Frame<'_>, draw: &mut dyn Draw) -> Result<RenderResult, Error> {
        let rect = self.state.rect;
        let x = rect.x + 18.0;
        let y = rect.y;
        let width = rect.width - 36.0;
        let summary = {
            let trip = self.trip.borrow();
            if trip.visible(frame.monotonic) {
                Some((trip.distance_text(), trip.duration_text()))
            } else {
                None
            }
        };
        let Some((distance, duration)) = summary else {
            self.greeting.set_rect(Rect {
                x,
                y: y + 28.0,
                width,
                height: 96.0,
            });
            self.greeting.render(frame, draw)?;
            self.message.set_rect(Rect {
                x,
                y: y + 132.0,
                width,
                height: 58.0,
            });
            self.message.render(frame, draw)?;
            return Ok(RenderResult::None);
        };

        self.title.set_rect(Rect {
            x,
            y: y + 20.0,
            width,
            height: 56.0,
        });
        self.title.render(frame, draw)?;
        let middle = x + width / 2.0;
        draw.rounded(
            Rect {
                x: middle.trunc(),
                y: (y + 98.0).trunc(),
                width: 2.0,
                height: 82.0,
            },
            0.0,
            paint::color(255, 255, 255, 32),
        )?;
        Self::render_value(
            &mut self.distance,
            &distance,
            Rect {
                x,
                y: y + 104.0,
                width: width / 2.0,
                height: 70.0,
            },
            frame,
            draw,
        )?;
        Self::render_value(
            &mut self.duration,
            &duration,
            Rect {
                x: middle,
                y: y + 104.0,
                width: width / 2.0,
                height: 70.0,
            },
            frame,
            draw,
        )?;
        Ok(RenderResult::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_ui_framework::{
        draw::TextDraw,
        geometry::MouseEvent,
        keys::KeyboardInput,
        text::Measure,
        widget::NavigationQueue,
    };
    use std::cell::Cell;

    #[derive(Default)]
    struct TextRecorder {
        texts: Vec<String>,
        rects: Vec<Rect>,
    }
    impl Measure for TextRecorder {
        fn measure(&self, _: Font, text: &str, size: f32, _: f32) -> Point {
            Point {
                x: 0.5 * size * text.chars().count() as f32,
                y: size,
            }
        }
    }
    impl Draw for TextRecorder {
        fn text(&mut self, text: TextDraw<'_>) -> Result<(), Error> {
            self.texts.push(text.text.into());
            Ok(())
        }
        fn rounded(&mut self, rect: Rect, _: f32, _: u32) -> Result<(), Error> {
            self.rects.push(rect);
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
        fn gradient(&mut self, _: Rect, _: [u32; 4]) -> Result<(), Error> {
            Ok(())
        }
    }

    fn frame<'a>(
        now: f64,
        keyboard: &'a KeyboardInput,
        navigation: &'a NavigationQueue,
    ) -> Frame<'a> {
        Frame {
            index: 1,
            now,
            monotonic: now,
            keyboard,
            navigation,
            dt: 1.0 / 60.0,
            target_fps: 60.0,
            awake: true,
            events: &[],
            last_event: MouseEvent::default(),
            cursor: Point::default(),
            wheel: 0.0,
            show_touches: false,
        }
    }

    #[test]
    fn renders_idle_greeting_or_ten_minute_trip_summary_and_opens_settings_on_tap() {
        let trip = Rc::new(RefCell::new(TripSummary::default()));
        let mut welcome = Welcome::new(trip.clone());
        let tapped = Rc::new(Cell::new(false));
        let flag = tapped.clone();
        welcome.on_settings = Some(Callback::new(move |()| flag.set(true)));
        welcome.set_rect(Rect {
            x: 0.0,
            y: 0.0,
            width: 536.0,
            height: 240.0,
        });

        let keyboard = KeyboardInput::default();
        let navigation = NavigationQueue::default();

        // Idle state: Korean greeting.
        let mut draw = TextRecorder::default();
        welcome
            .paint(&frame(10.0, &keyboard, &navigation), &mut draw)
            .unwrap();
        assert_eq!(draw.texts, vec!["안녕하세요!", "안전한 주행 되세요"]);
        assert!(draw.rects.is_empty());

        // Finished drive: displays post-drive summary for 10 minutes.
        {
            let mut t = trip.borrow_mut();
            t.start(100.0);
            t.distance_m = 12_300.0;
            t.duration_s = 15.0 * 60.0;
            t.expires_at = 1000.0 + 600.0;
            t.started_at = None;
        }
        let mut draw = TextRecorder::default();
        welcome
            .paint(&frame(1100.0, &keyboard, &navigation), &mut draw)
            .unwrap();
        assert_eq!(draw.texts, vec!["수고하셨습니다", "12.3km", "15분"]);
        assert_eq!(draw.rects.len(), 1);

        // After 10 minutes: reverts to idle greeting.
        let mut draw = TextRecorder::default();
        welcome
            .paint(&frame(1600.0, &keyboard, &navigation), &mut draw)
            .unwrap();
        assert_eq!(draw.texts, vec!["안녕하세요!", "안전한 주행 되세요"]);

        // Release triggers settings callback.
        welcome
            .mouse_release(
                Point { x: 100.0, y: 100.0 },
                &frame(1600.0, &keyboard, &navigation),
                &mut draw,
            )
            .unwrap();
        assert!(tapped.get());
    }
}
