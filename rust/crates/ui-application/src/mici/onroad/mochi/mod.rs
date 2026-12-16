//! Mochi full-screen C4 screensaver with 13 driving-state expressions
//! (`mici/onroad/mochi_screensaver.py`).
//!
//! Presentation-only overlay: long-pressing the onroad view activates the face,
//! tapping dismisses it, alerts take priority while visible, and nothing here
//! reads or mutates vehicle control.
pub(crate) mod paint;
#[cfg(test)]
mod tests;

use crate::{context::Context, params::Read, state::messages};
use openpilot_cereal::{
    car_capnp::{car_control::h_u_d_control::VisualAlert, car_state::GearShifter},
    log_capnp::{LaneChangeDirection, LaneChangeState},
};
use openpilot_ui_framework::{
    draw::Draw,
    geometry::{MouseEvent, Point, Rect},
    Error,
};

/// Minimum hold duration (seconds) to activate the screensaver.
pub const LONG_PRESS_S: f64 = 0.65;
/// Maximum pointer travel (px) allowed before a long press is cancelled.
pub const PRESS_SLOP: f64 = 28.0;
/// Throttle interval (seconds) between `MochiScreensaver` param reads.
pub(crate) const PARAM_POLL_S: f64 = 1.5;

const ENGAGE_HOLD_S: f64 = 2.5;
const DISENGAGE_HOLD_S: f64 = 3.5;
const LAUNCH_HOLD_S: f64 = 2.5;

/// All 13 driving-state facial expressions rendered by Mochi.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expression {
    Driving,
    Engage,
    Disengage,
    Start,
    Waiting,
    Accel,
    Decel,
    Emergency,
    LaneLeft,
    LaneRight,
    BlinkLeft,
    BlinkRight,
    Reverse,
}

/// Simplified gear state relevant to Mochi expression selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gear {
    #[default]
    Other,
    Drive,
    Reverse,
    Park,
}

impl Gear {
    fn from_shifter(shifter: Result<GearShifter, capnp::NotInSchema>) -> Self {
        match shifter {
            Ok(GearShifter::Reverse) => Self::Reverse,
            Ok(GearShifter::Park) => Self::Park,
            Ok(GearShifter::Drive) => Self::Drive,
            _ => Self::Other,
        }
    }
}

/// Active lane-change direction (`laneChangeStarting` / `laneChangeFinishing`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LaneChange {
    #[default]
    None,
    Left,
    Right,
}

impl LaneChange {
    fn from_meta(
        state: Result<LaneChangeState, capnp::NotInSchema>,
        direction: Result<LaneChangeDirection, capnp::NotInSchema>,
    ) -> Self {
        if matches!(
            state,
            Ok(LaneChangeState::LaneChangeStarting | LaneChangeState::LaneChangeFinishing)
        ) {
            match direction {
                Ok(LaneChangeDirection::Left) => Self::Left,
                Ok(LaneChangeDirection::Right) => Self::Right,
                _ => Self::None,
            }
        } else {
            Self::None
        }
    }
}

/// One frame's driving signals read from `carState`, `selfdriveState`,
/// `carControl`, and `modelV2`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DrivingInputs {
    pub engaged: bool,
    pub standstill: bool,
    pub v_ego: f64,
    pub a_ego: f64,
    pub actuators_accel: f64,
    pub gear: Gear,
    pub fcw: bool,
    pub lane_change: LaneChange,
    pub left_blinker: bool,
    pub right_blinker: bool,
}

/// Full-screen C4 Mochi screensaver state machine and renderer.
pub struct MochiScreensaver {
    enabled_param: bool,
    next_param_check: f64,
    prev_engaged: bool,
    prev_standstill: bool,
    engage_until: f64,
    disengage_until: f64,
    launch_until: f64,
    active: bool,
    press: Option<Point>,
    press_start: f64,
    start_time: f64,
}

impl MochiScreensaver {
    /// Creates a new screensaver anchored at the given monotonic timestamp.
    pub fn new(now_monotonic: f64) -> Self {
        Self {
            enabled_param: false,
            next_param_check: f64::NEG_INFINITY,
            prev_engaged: false,
            prev_standstill: false,
            engage_until: f64::NEG_INFINITY,
            disengage_until: f64::NEG_INFINITY,
            launch_until: f64::NEG_INFINITY,
            active: false,
            press: None,
            press_start: 0.0,
            start_time: now_monotonic,
        }
    }

    /// True while the `MochiScreensaver` setting is enabled and the car is onroad.
    pub fn gestures_enabled(&self, context: &Context) -> bool {
        self.gestures_enabled_when(context.ui.borrow().started)
    }

    pub(crate) fn gestures_enabled_when(&self, started: bool) -> bool {
        self.enabled_param && started
    }

    /// Processes pointer press/move/release events for long-press activation
    /// and tap-to-dismiss.
    pub fn handle_mouse_event(&mut self, context: &Context, event: MouseEvent) {
        let started = context.ui.borrow().started;
        let now = (context.now_monotonic)();
        self.on_mouse_event(event, started, now);
    }

    pub(crate) fn on_mouse_event(&mut self, event: MouseEvent, started: bool, now: f64) {
        if !self.gestures_enabled_when(started) {
            return;
        }
        if event.pressed {
            if self.active {
                self.active = false;
            } else {
                self.press = Some(event.pos);
                self.press_start = now;
            }
        } else if event.released
            || self.press.is_some_and(|start| {
                f64::from(event.pos.x - start.x).hypot(f64::from(event.pos.y - start.y))
                    > PRESS_SLOP
            })
        {
            self.press = None;
        }
    }

    /// Refreshes the `MochiScreensaver` setting (throttled every 1.5 s) and
    /// advances long-press hold detection.
    pub fn update_gesture(&mut self, context: &Context, alert_visible: bool, left_down: bool) {
        let now = (context.now_monotonic)();
        let started = context.ui.borrow().started;
        self.step_gesture(started, alert_visible, left_down, now, || {
            context.params.boolean("MochiScreensaver").unwrap_or(false)
        });
    }

    pub(crate) fn step_gesture(
        &mut self,
        started: bool,
        alert_visible: bool,
        left_down: bool,
        now: f64,
        read_param: impl FnOnce() -> bool,
    ) {
        if now >= self.next_param_check {
            self.enabled_param = read_param();
            self.next_param_check = now + PARAM_POLL_S;
        }
        if !self.gestures_enabled_when(started) {
            self.active = false;
            self.press = None;
        } else if self.press.is_some() {
            if alert_visible || !left_down {
                self.press = None;
            } else if now - self.press_start >= LONG_PRESS_S {
                self.active = true;
                self.press = None;
            }
        }
    }

    /// True when the full-screen Mochi face should be rendered this frame.
    pub fn is_active(&self, context: &Context, alert_visible: bool) -> bool {
        self.is_active_when(context.ui.borrow().started, alert_visible)
    }

    pub(crate) fn is_active_when(&self, started: bool, alert_visible: bool) -> bool {
        self.gestures_enabled_when(started) && self.active && !alert_visible
    }

    /// Draws the circular long-press hold progress ring around the touch point.
    pub fn render_press_progress(
        &self,
        context: &Context,
        rect: Rect,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let now = (context.now_monotonic)();
        self.paint_press_progress(rect, now, draw)
    }

    pub(crate) fn paint_press_progress(
        &self,
        rect: Rect,
        now: f64,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let Some(pos) = self.press else {
            return Ok(());
        };
        let progress = ((now - self.press_start) / LONG_PRESS_S).clamp(0.0, 1.0);
        paint::draw_press_progress(draw, rect, pos, progress)
    }

    /// Selects the current expression and updates transition timers.
    pub(crate) fn detect_state(&mut self, input: DrivingInputs, now: f64) -> Expression {
        let engaged = input.engaged;
        let standstill = input.standstill;

        if engaged && !self.prev_engaged {
            self.engage_until = now + ENGAGE_HOLD_S;
        } else if !engaged && self.prev_engaged {
            self.disengage_until = now + DISENGAGE_HOLD_S;
        }

        if self.prev_standstill && !standstill && input.v_ego > 0.3 {
            self.launch_until = now + LAUNCH_HOLD_S;
        }

        self.prev_engaged = engaged;
        self.prev_standstill = standstill;

        if input.gear == Gear::Reverse {
            return Expression::Reverse;
        }
        if input.gear == Gear::Park {
            return Expression::Disengage;
        }

        // Emergency braking / FCW
        if input.fcw
            || (input.v_ego > 1.0
                && (input.a_ego < -3.2 || (engaged && input.actuators_accel < -3.0)))
        {
            return Expression::Emergency;
        }

        // Hard deceleration
        if input.v_ego > 2.0
            && (input.a_ego < -1.5 || (engaged && input.actuators_accel < -1.8))
        {
            return Expression::Decel;
        }

        // Hard acceleration
        if input.v_ego > 2.0
            && (input.a_ego > 1.4 || (engaged && input.actuators_accel > 1.4))
        {
            return Expression::Accel;
        }

        // Lane change
        if engaged {
            match input.lane_change {
                LaneChange::Left => return Expression::LaneLeft,
                LaneChange::Right => return Expression::LaneRight,
                LaneChange::None => {}
            }
        }

        // Blinkers (single side only; ignore hazard lights)
        if input.left_blinker && !input.right_blinker {
            return Expression::BlinkLeft;
        }
        if input.right_blinker && !input.left_blinker {
            return Expression::BlinkRight;
        }

        // Launch from stop
        if now < self.launch_until && input.gear == Gear::Drive {
            return Expression::Start;
        }

        // Engage / Disengage transition
        if now < self.engage_until && engaged {
            return Expression::Engage;
        }
        if now < self.disengage_until && !engaged {
            return Expression::Disengage;
        }

        // Waiting at red light / standstill (only when engaged in Drive)
        if engaged && input.gear == Gear::Drive && standstill {
            return Expression::Waiting;
        }

        if engaged {
            Expression::Driving
        } else {
            Expression::Disengage
        }
    }

    /// Reads driving state from `Context` and renders the Mochi face across `rect`.
    pub fn render(
        &mut self,
        context: &Context,
        rect: Rect,
        draw: &mut dyn Draw,
    ) -> Result<(), Error> {
        let elapsed = (context.now_monotonic)() - self.start_time;
        let input = {
            let messages = context.messages.borrow();
            let sm = &messages.state;
            let cs = messages::car_state(sm)?;
            let ss = messages::selfdrive_state(sm)?;
            let cc = messages::car_control(sm)?;
            let md = messages::model(sm)?;
            let hud = cc.get_hud_control().map_err(crate::Error::from)?;
            let actuators = cc.get_actuators().map_err(crate::Error::from)?;
            let meta = md.get_meta().map_err(crate::Error::from)?;
            DrivingInputs {
                engaged: ss.get_enabled(),
                standstill: cs.get_standstill(),
                v_ego: f64::from(cs.get_v_ego()),
                a_ego: f64::from(cs.get_a_ego()),
                actuators_accel: f64::from(actuators.get_accel()),
                gear: Gear::from_shifter(cs.get_gear_shifter()),
                fcw: hud.get_visual_alert() == Ok(VisualAlert::Fcw),
                lane_change: LaneChange::from_meta(
                    meta.get_lane_change_state(),
                    meta.get_lane_change_direction(),
                ),
                left_blinker: cs.get_left_blinker(),
                right_blinker: cs.get_right_blinker(),
            }
        };
        let _ = self.paint(draw, rect, input, elapsed)?;
        Ok(())
    }

    pub(crate) fn paint(
        &mut self,
        draw: &mut dyn Draw,
        rect: Rect,
        input: DrivingInputs,
        now: f64,
    ) -> Result<Expression, Error> {
        let state = self.detect_state(input, now);
        paint::draw_screensaver(draw, rect, state, now)?;
        Ok(state)
    }
}
