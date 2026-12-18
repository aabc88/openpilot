use crate::{
    indicator::{
        boundary::BoundaryIndicator,
        lane::{manual_boundary, MANUAL_INDICATOR_MIN_SPEED},
        observer::{ModelIndicator, ObserverInput},
    },
    lever::{
        lever_maneuver, DriverPress, LaneCrossing, LaneSettled, LeverChoice, LeverForcedTurn,
        LeverRequestWait, LEVER_REQUEST_WAIT_S, STALK_QUEUE_GUARD_S,
    },
    side::SideState,
    types::{
        maximum, minimum, Config, IndicatorConfig, Input, InvalidModel, Maneuver, Navigation,
        State, DT, MIN_SPEED, POCKET_MIN_SPEED,
    },
};
use serde::Serialize;

#[derive(Serialize)]
pub struct DesireHelper {
    #[serde(skip)]
    lane_colors: Option<[Option<&'static str>; 2]>,
    #[serde(skip)]
    yellow_seen: [Option<f64>; 2],
    #[serde(skip)]
    ev4_lamp: crate::ev4::turn_signal::TurnSignal,
    #[serde(skip)]
    ev4: crate::ev4::Policy,
    // The camera/map display may withhold the count. Never feed it into ATC.
    #[serde(skip)]
    display_position: crate::ev4::lane::Position,
    #[serde(skip)]
    pub ev4_enabled: bool,
    pub frame: u64,
    pub lane_change_state: State,
    pub lane_change_direction: u8,
    /// This frame's lane change waited on NooLaneLineGuard.
    pub noo_line_blocked: bool,
    /// This frame's turn desire waited on the NOO model's centre line (left) or
    /// solid edge (right).
    pub noo_turn_held: bool,
    pub lane_change_timer: f64,
    pub lane_change_ll_prob: f64,
    pub lane_change_delay: f64,
    pub maneuver_type: Maneuver,
    pub desire: u8,
    pub turn_direction: u8,
    pub enable_turn_desires: bool,
    pub turn_desire_state: bool,
    pub desire_disable_count: u32,
    pub turn_disable_count: u32,
    pub left: SideState,
    pub right: SideState,
    pub blinker_ignore: bool,
    pub driver_blinker_state: u8,
    pub carrot_blinker_state: u8,
    pub carrot_lane_change_count: u32,
    pub carrot_cmd_index_last: i64,
    pub atc_type: String,
    pub atc_active: u8,
    pub auto_lane_change_enable: bool,
    pub next_lane_change: bool,
    #[serde(skip)]
    atc_repeat_crossed: bool,
    #[serde(skip)]
    atc_dashed_count: u32,
    #[serde(skip)]
    atc_dashed_time: f64,
    pub keep_pulse_timer: f64,
    pub config: Config,
    pub prev_desire_enabled: bool,
    pub desire_log: String,
    pub lane_change_available_left: bool,
    pub lane_change_available_right: bool,
    /// 이번 회전(ATC turn 단계)에서 포켓차로로 이미 한 번 옮겼는지
    pub pocket_done: bool,
    /// The on-ramp merge's one lane change is done (or the driver made it).
    pub merge_done: bool,
    /// Seconds an ATC request has waited in Off since its lane change ended
    /// unfinished; ATC_RETRY_S re-arms it (see the Off state).
    pub atc_retry_timer: f64,
    /// Driver torque cancels of this ATC request; ATC_CANCELS_MAX stops the retries.
    pub atc_cancels: u8,
    #[serde(skip)]
    stalk_counts: Option<[u8; 2]>,
    #[serde(skip)]
    queued_lane_change: u8,
    #[serde(skip)]
    double_tap_side: u8,
    #[serde(skip)]
    queued_from_double: bool,
    #[serde(skip)]
    last_press_side: u8,
    #[serde(skip)]
    last_press_frame: Option<u64>,
    /// modelV2.meta.laneChangeDouble: double one-touch queued a second lane change.
    #[serde(skip)]
    pub lane_change_double: bool,
    /// modelV2.meta.autoOvertakeDirection: left (1) for pass, right (2) for return.
    #[serde(skip)]
    pub auto_overtake_direction: u8,
    /// modelV2.meta.keepRightLaneChange: timed lane 1 to lane 2 return, latched at start.
    #[serde(skip)]
    pub keep_right_lane_change: bool,
    /// modelV2.meta.cityLaneSignalRequestMonoTime: active stock-navigation pre-signal attempt.
    #[serde(skip)]
    pub city_lane_signal_request_ns: u64,
    #[serde(skip)]
    finishing_timer: f64,
    #[serde(skip)]
    lane_change_busy_time: f64,
    #[serde(skip)]
    atc_pre_lane_cancel_time: f64,
    #[serde(skip)]
    queued_wait: f64,
    #[serde(skip)]
    lever_wait: LeverRequestWait,
    #[serde(skip)]
    driver_press: DriverPress,
    /// The lamp mask in force comes from a source that does not move the lever.
    #[serde(skip)]
    own_lamp_solo: bool,
    /// This frame's driver lamp is visible only through `driver_press`.
    #[serde(skip)]
    press_unmasked: bool,
    #[serde(skip)]
    lever_forced_turn: LeverForcedTurn,
    #[serde(skip)]
    crossing: LaneCrossing,
    #[serde(skip)]
    settled: LaneSettled,
    /// modelV2.meta.laneChangeBlinkerHold
    #[serde(skip)]
    pub blinker_hold_direction: u8,
    /// modelV2.meta.leverTurn: the turn desire comes from a latched lever.
    #[serde(skip)]
    pub lever_turn: bool,
    /// 회전 붙잡기: 회전 desire 로 돌기 시작한 방향과, 그동안 모델 기준으로 돈 각도(도)
    pub turn_hold_side: u8,
    /// 이번 주행에서 그쪽 BSD(사각지대) 신호가 한 번이라도 켜졌나 [왼, 오]
    pub bsd_seen: [bool; 2],
    pub turn_hold_heading: f64,
    #[serde(skip)]
    turn_hold_time: f64,
    /// 내비 회전(ATC)의 회전 desire 를 회전 지점 가까이에서만 낸다: 기다리는 쪽(0 없음),
    /// 한 번 열리면 이 안내가 끝날 때까지 연 채로 둔다
    #[serde(skip)]
    turn_near_wait: u8,
    #[serde(skip)]
    turn_near_open: bool,
    /// md: the recognizer's stop line in this turn phase — last distance seen
    /// and seconds since.
    #[serde(skip)]
    turn_stop_seen: Option<f64>,
    #[serde(skip)]
    turn_stop_lost: f64,
    /// Physical-indicator observers (carrot `boundary_indicator_supported`:
    /// any non-passive car, or a Kick car).
    #[serde(skip)]
    pub indicator_supported: bool,
    /// carrot `kick_supported`: the panda may kick the lamp itself
    /// (HyundaiSafetyFlags.CANFD_BLINKER_KICK); the lamp is then read through
    /// the verified lever while it is masked.
    #[serde(skip)]
    pub kick_supported: bool,
    #[serde(skip)]
    pub indicator_config: IndicatorConfig,
    #[serde(skip)]
    pub boundary_indicator: BoundaryIndicator,
    #[serde(skip)]
    pub model_indicator: ModelIndicator,
    #[serde(skip)]
    pub indicator_journal_time: f64,
    /// modelV2.meta.autoTurnSignal: an ATC- or Bluetooth-remote-originated maneuver.
    #[serde(skip)]
    pub auto_turn_signal: u8,
    #[serde(skip)]
    pub auto_turn_signal_lane_change: bool,
    /// The pending or running lane change came from a Bluetooth remote
    /// `laneLeft/laneRight` (not navigation `LANECHANGE`, not voice).
    #[serde(skip)]
    pub remote_lane: bool,
    /// carrot 1aebc9dc4: latched at a maneuver start the ATC itself began;
    /// for its audio only, never steering or lamp admission.
    #[serde(skip)]
    pub atc_lane_change: bool,
    /// carrot bd6e53745/40d6e529a: an admitted native TBT lane permission and
    /// a fresh accepted remote tap, from the ownership journal.
    #[serde(skip)]
    tbt_lane_signal: bool,
    #[serde(skip)]
    bluetooth_lane_signal: u8,
    /// The driver blinker this frame came from the TBT permission.
    #[serde(skip)]
    tbt_lane_input: bool,
    /// Turn desire re-pulse for the driving model (see `model_desire`).
    #[serde(skip)]
    pub turn_pulse: TurnPulse,
    /// Tesla automatic turn signals (carrot `tesla_auto_signals`).
    #[serde(skip)]
    pub tesla: Tesla,
    /// Voice lane-change intent (carrot `AssistantLane`).
    #[serde(skip)]
    pub assistant: crate::indicator::assistant::AssistantLane,
    /// Echo-check retention for countersteer-vetoed auto overtake/return pulses.
    #[serde(skip)]
    vetoed_pulse_side: u8,
    #[serde(skip)]
    vetoed_pulse_frames: u32,
    /// Centerline wrong-way return guard (yellow line on right -> return right when safe).
    #[serde(skip)]
    centerline_wrong_way_timer: f64,
    #[serde(skip)]
    pub centerline_return_active: bool,
    #[serde(skip)]
    centerline_guard_cooldown: f64,
}

/// The Tesla automatic-signal state of carrot's DesireHelper.
#[derive(Clone, Debug, Default)]
pub struct Tesla {
    pub enabled: bool,
    /// modelV2.meta.autoTurnSignalDirection / RequestId.
    pub signal_direction: u8,
    pub signal_request_id: u64,
    counter: u64,
    lane_completed: bool,
    lane_direction: u8,
    app_direction: u8,
    app_wait: f64,
    app_deadline: f64,
    atc_type: String,
    driver_counts: Option<[u8; 2]>,
    manual_direction: u8,
    manual_grace: f64,
    journey: crate::indicator::tesla_turn::TeslaTurnJourney,
}

impl Default for DesireHelper {
    fn default() -> Self {
        Self {
            frame: 0,
            lane_change_state: State::Off,
            lane_change_direction: 0,
            noo_line_blocked: false,
            noo_turn_held: false,
            lane_change_timer: 0.0,
            lane_change_ll_prob: 1.0,
            lane_change_delay: 0.0,
            maneuver_type: Maneuver::None,
            desire: 0,
            turn_direction: 0,
            enable_turn_desires: true,
            turn_desire_state: false,
            desire_disable_count: 0,
            turn_disable_count: 0,
            left: SideState::new("left"),
            right: SideState::new("right"),
            blinker_ignore: false,
            driver_blinker_state: 0,
            carrot_blinker_state: 0,
            carrot_lane_change_count: 0,
            carrot_cmd_index_last: 0,
            atc_type: String::new(),
            atc_active: 0,
            lane_colors: None,
            yellow_seen: [None; 2],
            ev4_lamp: Default::default(),
            ev4: Default::default(),
            display_position: Default::default(),
            ev4_enabled: false,
            auto_lane_change_enable: false,
            next_lane_change: false,
            atc_repeat_crossed: false,
            atc_dashed_count: 0,
            atc_dashed_time: 0.0,
            keep_pulse_timer: 0.0,
            config: Config::default(),
            prev_desire_enabled: false,
            desire_log: String::new(),
            lane_change_available_left: false,
            lane_change_available_right: false,
            pocket_done: false,
            merge_done: false,
            atc_retry_timer: 0.0,
            atc_cancels: 0,
            stalk_counts: None,
            queued_lane_change: 0,
            double_tap_side: 0,
            queued_from_double: false,
            last_press_side: 0,
            last_press_frame: None,
            lane_change_double: false,
            auto_overtake_direction: 0,
            keep_right_lane_change: false,
            city_lane_signal_request_ns: 0,
            finishing_timer: 0.0,
            lane_change_busy_time: -1e9,
            atc_pre_lane_cancel_time: -1e9,
            queued_wait: 0.0,
            lever_wait: LeverRequestWait::default(),
            driver_press: DriverPress::default(),
            own_lamp_solo: false,
            press_unmasked: false,
            lever_forced_turn: LeverForcedTurn::default(),
            crossing: LaneCrossing::default(),
            settled: LaneSettled::default(),
            blinker_hold_direction: 0,
            lever_turn: false,
            turn_hold_side: 0,
            bsd_seen: [false; 2],
            turn_hold_heading: 0.0,
            turn_hold_time: 0.0,
            turn_near_wait: 0,
            turn_near_open: false,
            turn_stop_seen: None,
            turn_stop_lost: 0.0,
            indicator_supported: false,
            kick_supported: false,
            indicator_config: IndicatorConfig::default(),
            boundary_indicator: BoundaryIndicator::new(
                None,
                manual_boundary,
                MANUAL_INDICATOR_MIN_SPEED,
            ),
            model_indicator: ModelIndicator::default(),
            indicator_journal_time: 0.,
            auto_turn_signal: 0,
            auto_turn_signal_lane_change: false,
            remote_lane: false,
            atc_lane_change: false,
            tbt_lane_signal: false,
            bluetooth_lane_signal: 0,
            tbt_lane_input: false,
            turn_pulse: TurnPulse::default(),
            tesla: Tesla::default(),
            assistant: crate::indicator::assistant::AssistantLane::default(),
            vetoed_pulse_side: 0,
            vetoed_pulse_frames: 0,
            centerline_wrong_way_timer: 0.0,
            centerline_return_active: false,
            centerline_guard_cooldown: 0.0,
        }
    }
}

/// The driving model sees a desire only as a pulse on its rising edge and
/// forgets it about 6.6 s later (EV6 route 00000071, 12-01: ATC turns asked
/// 40 m ahead at 20 km/h faded at +6.6/+6.7/+6.6 s and the car went straight
/// or the driver turned). While a turn desire is held, the model has dropped
/// it and the car has not begun the turn, the model input goes dark for one
/// frame so the next frame is a fresh pulse. Never once the car has turned
/// `TURN_DONE_DEG`: a finished turn must not be asked again.
///
/// That limit was first the steering wheel past 45°, which a slow turn reaches
/// long before the car has turned: EV6 12-03 (routes 00000074 seg 3-4,
/// 0000007a seg 17) asked the turn 51/52 m ahead, the model began it (wheel
/// 127°/58°) and forgot it after 6.4/6.7 s, 16/11 m before the turn point,
/// with the car only 36°/28° round; the wheel unwound and the driver turned.
#[derive(Clone, Debug, Default)]
pub struct TurnPulse {
    held: u8,
    since_pulse: f64,
    /// Degrees the car has turned since the desire began (model yaw rate).
    heading: f64,
    gap: bool,
}

impl TurnPulse {
    /// At least this long between pulses, so the model has answered the last.
    pub const MIN_INTERVAL: f64 = 1.0;
    /// The car turned this far since the desire began: the turn is done.
    pub const TURN_DONE_DEG: f64 = 45.0;

    /// `yaw_rate`: the model's orientation rate now (rad/s).
    pub fn update(&mut self, desire: u8, desire_state: &[f64; 8], yaw_rate: f64) {
        if !matches!(desire, 1 | 2) || desire != self.held {
            *self = Self {
                held: if matches!(desire, 1 | 2) { desire } else { 0 },
                ..Self::default()
            };
            return;
        }
        self.since_pulse += DT;
        if yaw_rate.is_finite() {
            self.heading += yaw_rate.abs().to_degrees() * DT;
        }
        let forgotten = desire_state[usize::from(desire)] < 0.5;
        self.gap = !self.gap
            && forgotten
            && self.since_pulse >= Self::MIN_INTERVAL
            && self.heading < Self::TURN_DONE_DEG;
        if self.gap {
            self.since_pulse = 0.;
        }
    }

    /// One dark frame before a re-pulse.
    pub fn gap(&self) -> bool {
        self.gap
    }
}

impl DesireHelper {
    pub fn ev4_prepare_direction(&self) -> u8 {
        self.ev4.prepare_direction
    }
    pub fn display_lane_position(&self) -> (u8, u8, bool, u8) {
        let p = &self.display_position;
        (p.lane, p.count, p.sensor, p.confidence)
    }

    pub fn ev4_lane_position(&self) -> (u8, u8, u8) {
        self.ev4.lane_position()
    }
    /// The desire fed to the driving model: `desire`, except one dark frame
    /// that re-arms a held turn the model forgot (`TurnPulse`). Publications
    /// (modelV2.meta.desire, lamps) keep using `desire`.
    pub fn model_desire(&self) -> u8 {
        if self.turn_pulse.gap() {
            0
        } else {
            self.desire
        }
    }

    /// carrot's `DesireHelper(boundary_indicator_supported=...)`; `journal`
    /// is `boundary-indicator.json` as `(time, direction, mask)`.
    pub fn new(supported: bool, journal: Option<(f64, i64, Option<i64>)>) -> Self {
        Self {
            indicator_supported: supported,
            boundary_indicator: BoundaryIndicator::new(
                journal.filter(|_| supported),
                manual_boundary,
                MANUAL_INDICATOR_MIN_SPEED,
            ),
            ..Self::default()
        }
    }

    /// carrot `DesireHelper(kick_supported=...)`: also runs the observers.
    pub fn with_kick(mut self, kick: bool) -> Self {
        self.kick_supported = kick;
        self
    }

    /// carrot `DesireHelper(tesla_auto_signals=...)`; `counter_ns` seeds the
    /// request id as `time.monotonic_ns()` does.
    /// carrot `AssistantLane(fingerprint=..., native_signal=...)`.
    pub fn with_assistant(mut self, fingerprint: &str, native_signal: bool) -> Self {
        self.assistant = crate::indicator::assistant::AssistantLane::new(
            crate::indicator::assistant::ROOT,
            fingerprint,
            native_signal,
        );
        self
    }

    pub fn with_ev4(mut self, enabled: bool) -> Self {
        self.ev4_enabled = enabled;
        self
    }

    pub fn with_tesla(mut self, enabled: bool, counter_ns: u64) -> Self {
        self.tesla.enabled = enabled;
        self.tesla.counter = counter_ns;
        self
    }

    /// carrot `_update_driver_blinker` Tesla branch: the stalk, not the lamp.
    /// `lamp` is the masked lamp, `driver_lamps` the lamp compared with the
    /// lever (the raw lamp on a Kick car, carrot 6393f9518).
    fn tesla_driver(
        &mut self,
        car: &crate::types::Car,
        lamp: u8,
        driver_lamps: u8,
        valid: bool,
    ) -> u8 {
        let t = &mut self.tesla;
        let driver = car.turn_signal_driver_direction;
        let counts = car.stalk_counts;
        let last = t.driver_counts.replace(counts);
        let (left, right) = last.map_or((false, false), |l| (counts[0] != l[0], counts[1] != l[1]));
        let press = if left != right {
            if left {
                1
            } else {
                2
            }
        } else {
            0
        };
        if driver_lamps == 3 {
            t.manual_direction = 0;
            t.manual_grace = 0.;
            lamp
        } else if !valid || !car.turn_signal_driver_valid {
            t.manual_direction = 0;
            t.manual_grace = 0.;
            0
        } else if matches!(driver, 1 | 2) || press != 0 {
            t.manual_direction = if driver != 0 { driver } else { press };
            t.manual_grace = 1.;
            t.manual_direction
        } else if driver_lamps == t.manual_direction && driver_lamps != 0 {
            t.manual_grace = 0.5;
            t.manual_direction
        } else if lamp != 3 && t.manual_grace > DT {
            t.manual_grace -= DT;
            0
        } else {
            t.manual_direction = 0;
            t.manual_grace = 0.;
            0
        }
    }

    /// carrot `_update_auto_app_request`.
    fn tesla_app_request(
        &mut self,
        input: &Input,
        remote: Option<&str>,
        driver: u8,
        stalk_press: u8,
    ) {
        let (car, nav) = (&input.car, &input.navigation);
        let new_command =
            nav.command_index != self.carrot_cmd_index_last && nav.command == "LANECHANGE";
        if new_command {
            // Consume even rejected commands: recovery must never replay an old action.
            self.carrot_cmd_index_last = nav.command_index;
        }
        let requested = match remote {
            Some("laneLeft") => 1,
            Some("laneRight") => 2,
            _ if new_command && nav.argument == "LEFT" => 1,
            _ if new_command && nav.argument == "RIGHT" => 2,
            _ => 0,
        };
        let waiting = matches!(self.lane_change_state, State::Off | State::PreLaneChange);
        let now = input.indicator.boot;
        let permitted = input.lateral_active
            && car.can_valid
            && !car.trailer_connected
            && !car.vehicle_sensors_invalid
            && car.drive
            && car.turn_signal_driver_valid
            && driver == 0
            && stalk_press == 0
            && self.tesla.manual_direction == 0
            && !(car.left_blinker && car.right_blinker)
            && (!waiting || car.v_ego >= MIN_SPEED)
            && self.desire_disable_count == 0;
        if self.tesla.app_direction != 0 && waiting {
            self.tesla.app_wait += DT;
        }
        let expired = waiting
            && self.tesla.app_direction != 0
            && (self.tesla.app_wait >= 10. || now >= self.tesla.app_deadline);
        if !permitted || expired {
            if self.tesla.app_direction != 0 && driver == 0 {
                self.lane_change_state = State::Off;
                self.lane_change_direction = 0;
            }
            self.tesla.app_direction = 0;
        }
        if requested != 0
            && permitted
            && self.tesla.app_direction == 0
            && self.lane_change_state == State::Off
            && self.tesla.signal_request_id == 0
        {
            self.tesla.app_direction = requested;
            self.tesla.app_wait = 0.;
            self.tesla.app_deadline = now + 10.;
        }
    }

    /// carrot `_update_auto_signal`.
    fn tesla_auto_signal(
        &mut self,
        input: &Input,
        atc_enabled: bool,
        atc: u8,
        driver: u8,
        previous: State,
    ) {
        let car = &input.car;
        let nav = &input.navigation;
        if self.atc_type != self.tesla.atc_type {
            self.tesla.lane_completed = false;
        }
        self.tesla.atc_type.clone_from(&self.atc_type);
        if previous == State::Finishing && self.lane_change_state != previous {
            self.tesla.lane_completed = true;
        }
        if self.lane_change_state == State::Starting && previous != self.lane_change_state {
            self.tesla.lane_completed = false;
        }
        if (self.carrot_lane_change_count > 0 || self.tesla.app_direction != 0)
            && previous == State::Off
            && self.lane_change_state == State::PreLaneChange
        {
            self.tesla.lane_completed = false;
        }
        let common = !car.cruise_cancel_state
            && car.can_valid
            && !car.trailer_connected
            && !car.vehicle_sensors_invalid
            && car.drive
            && car.turn_signal_driver_valid
            && driver == 0
            && self.tesla.manual_direction == 0
            && !(car.left_blinker && car.right_blinker)
            && self.desire_disable_count == 0;
        let stopped_hold = self.tesla.journey.direction != 0
            && input.indicator.turn_hold_allowed
            && car.standstill
            && car.v_ego.is_finite()
            && car.v_ego.abs() < 0.1
            && self.tesla.signal_request_id != 0
            && car.auto_turn_signal_ready_request_id == self.tesla.signal_request_id;
        let turn_desire = if atc_enabled {
            match self.desire {
                1 => 1,
                2 => 2,
                // The turn desire waits for the turn point; the lamp does not.
                _ => self.turn_near_wait,
            }
        } else {
            0
        };
        let mut direction = self
            .tesla
            .journey
            .update(crate::indicator::tesla_turn::JourneyInput {
                now: input.indicator.now,
                car,
                pose: input.indicator.turn_pose,
                nav: &self.atc_type,
                distance: Some(nav.x_dist_to_turn),
                desire: turn_desire,
                permitted: common && (input.lateral_active || stopped_hold),
                lateral_active: input.lateral_active,
            });
        let permitted = common && input.lateral_active;
        if !permitted || self.lane_change_state == State::Off || self.tesla.lane_completed {
            if !permitted && self.tesla.lane_direction != 0 {
                self.tesla.lane_completed = true;
            }
            self.tesla.lane_direction = 0;
        } else if atc_enabled
            && self.tesla.lane_direction == 0
            && (self.lane_change_state == State::PreLaneChange || previous == State::PreLaneChange)
        {
            // The FSM owns the maneuver, including a bounded App wait.
            self.tesla.lane_direction = if atc == 1 { 1 } else { 2 };
        }
        if permitted && direction == 0 && !self.tesla.journey.consumed {
            if self.tesla.lane_direction != 0 {
                direction = self.tesla.lane_direction;
            } else if !self.tesla.lane_completed
                && self.atc_active != 2
                && !self.blinker_ignore
                && matches!(self.atc_type.as_str(), "atc left" | "atc right")
                && matches!(nav.x_turn_info, 1 | 2)
                && 0. < nav.x_dist_to_turn
                && nav.x_dist_to_turn <= (car.v_ego * 8. + 20.).max(40.).min(250.)
            {
                direction = if nav.x_turn_info == 1 { 1 } else { 2 };
            }
        }
        if direction != 0 && direction != self.tesla.signal_direction {
            self.tesla.counter += 1;
        }
        self.tesla.signal_direction = direction;
        self.tesla.signal_request_id = if direction != 0 {
            self.tesla.counter
        } else {
            0
        };
    }

    fn update_indicators(&mut self, input: &Input) {
        let indicator = &input.indicator;
        if self.indicator_supported && (self.frame == 1 || self.frame.is_multiple_of(20)) {
            if let Some(config) = indicator.config {
                self.indicator_config = config;
            }
        }
        let kick = self.kick_supported && self.indicator_config.kick;
        self.tbt_lane_signal =
            kick && self.indicator_config.auto_blinker_mode2 && indicator.tbt_lane_request;
        self.bluetooth_lane_signal = if kick { indicator.bluetooth_lane } else { 0 };
        if self.indicator_supported {
            // Restores masks after a restart and acknowledges low-speed TBT
            // ownership. Read every frame: a lamp the comma lights itself shows
            // up ~40 ms after it is journalled, and read once a second it was
            // taken as the driver's lever (route 00000ccf, 202 s: the turn-lane
            // request below 30 km/h was cancelled 0.1 s after it began).
            if let Some((stamp, direction)) = indicator.journal {
                let now = indicator.now;
                if stamp.is_finite()
                    && self.indicator_journal_time < stamp
                    && stamp <= now
                    && now - stamp < 20.
                    && matches!(direction, 1..=3)
                {
                    self.boundary_indicator.own(now, direction as u8);
                    self.own_lamp_solo = indicator.journal_solo;
                    self.indicator_journal_time = stamp;
                }
            }
        }
        if self.indicator_supported {
            let now = indicator.now;
            // Reset parking evidence while CANCEL is latched; keep lamp
            // isolation so an OEM one-touch tail cannot become steering.
            let busy = input.car.cruise_cancel_state
                || matches!(self.lane_change_state, State::Starting | State::Finishing);
            let config = self.indicator_config;
            self.boundary_indicator.update(
                now,
                &input.car,
                &input.model,
                config.boundary,
                indicator.valid,
                busy,
            );
            if self
                .model_indicator
                .active
                .as_ref()
                .is_some_and(|a| a.source() == "manual")
                && !config.boundary
            {
                self.model_indicator.active = None;
            }
            let manual_edge = self.boundary_indicator.request_direction;
            self.model_indicator.update(
                ObserverInput {
                    now,
                    car: &input.car,
                    model: &input.model,
                    valid: indicator.valid,
                    lateral_active: input.lateral_active,
                    desire_enabled: config.model_desire,
                    path_enabled: config.model_path,
                    busy,
                    manual_edge,
                    command_curvature: indicator.curvature,
                    feedback: indicator.feedback.as_ref(),
                    manual_turn_enabled: config.manual_turn,
                    yaw_rate: indicator.yaw_rate,
                    manual_minimum: config.manual_minimum,
                },
                &mut self.boundary_indicator,
            );
        } else if self.boundary_indicator.blocked != 0 || !self.boundary_indicator.initialized {
            // Expire a voice-owned lamp mask without PE-only geometry observation.
            self.boundary_indicator.update(
                indicator.now,
                &input.car,
                &input.model,
                false,
                indicator.assistant_valid,
                false,
            );
        }
    }

    /// `indicatorPrepareDirection/Source`: display only, never actuation.
    pub fn indicator_preparation(&self) -> (u8, &'static str) {
        if self.model_indicator.active.is_some() {
            return (0, "");
        }
        let config = self.indicator_config;
        let mut preparation = self.model_indicator.candidate.filter(|(_, source)| {
            if *source == "model_path" {
                config.model_path
            } else {
                config.model_desire
            }
        });
        if config.boundary {
            if let Some(episode) = &self.boundary_indicator.episode {
                preparation = Some((episode.direction, "manual"));
            }
        }
        if config.manual_turn {
            if let Some(candidate) = self.model_indicator.manual_turn.candidate {
                preparation = Some(candidate);
            }
        }
        preparation.unwrap_or((0, ""))
    }
    /// Side of a lever press since the last update. The lamp cannot show a press while
    /// already flashing; the counters can, and never miss a press between updates.
    /// A lever press that can only be the driver's: no comma lamp is being
    /// masked, or the masked one was lit without moving the lever. Read before
    /// `stalk_press`, which consumes the count. Kick and Tesla cars have their
    /// own verified lever.
    fn driver_lever_press(&self, car: &crate::types::Car) -> u8 {
        let trusted = !self.tesla.enabled
            && !self.kick_supported
            && car.can_valid
            && self.assistant.signal_id().is_empty()
            && (self.boundary_indicator.blocked == 0 || self.own_lamp_solo);
        let Some(last) = self.stalk_counts.filter(|_| trusted) else {
            return 0;
        };
        match (
            car.stalk_counts[0] != last[0],
            car.stalk_counts[1] != last[1],
        ) {
            (true, false) => 1,
            (false, true) => 2,
            _ => 0,
        }
    }

    fn stalk_press(&mut self, car: &crate::types::Car, valid: bool) -> u8 {
        let counts = car.stalk_counts;
        let Some(last) = self.stalk_counts.replace(counts) else {
            return 0;
        };
        if self.tesla.enabled || (self.kick_supported && self.boundary_indicator.blocked != 0) {
            let (left, right) = (counts[0] != last[0], counts[1] != last[1]);
            if (car.left_blinker && car.right_blinker)
                || !valid
                || !car.turn_signal_driver_valid
                || left == right
            {
                return 0;
            }
            let direction = if left { 1 } else { 2 };
            let driver = car.turn_signal_driver_direction;
            return if driver == 0 || driver == direction {
                direction
            } else {
                0
            };
        }
        if counts[0] != last[0] {
            1
        } else if counts[1] != last[1] {
            2
        } else {
            0
        }
    }

    fn update_centerline_return_guard(
        &mut self,
        input: &Input,
        below_speed: bool,
        trailer: bool,
        driver_enabled: bool,
        stalk_press: u8,
        remote: Option<&str>,
    ) {
        self.centerline_guard_cooldown = maximum(0.0, self.centerline_guard_cooldown - DT);
        if !self.config.ev4.centerline_return_guard
            || driver_enabled
            || stalk_press != 0
            || !input.lateral_active
            || trailer
            || below_speed
            || remote.is_some()
            || self.turn_desire_state
            || !matches!(
                input.navigation.atc_type.as_str(),
                "" | "none" | "none prepare" | "straight" | "straight prepare"
            )
        {
            self.centerline_wrong_way_timer = 0.0;
            self.centerline_return_active = false;
            return;
        }
        let left_yellow = input.car.left_lane_line.div_euclid(10) == 2;
        let right_yellow = input.car.right_lane_line.div_euclid(10) == 2;
        if self.lane_change_state != State::Off {
            if !right_yellow {
                self.centerline_return_active = false;
            }
            return;
        }
        self.centerline_return_active = false;
        if right_yellow && !left_yellow {
            self.centerline_wrong_way_timer += DT;
        } else {
            self.centerline_wrong_way_timer = 0.0;
        }
        let right_clear = !self.right.side_object_detected
            && self.right.bsd_hold_counter == 0
            && !input.car.right_blindspot
            && self.right.lane_width >= 2.2;
        if self.centerline_wrong_way_timer >= 1.5
            && self.centerline_guard_cooldown <= 0.0
            && self.carrot_lane_change_count == 0
            && right_clear
        {
            self.carrot_lane_change_count = (0.2 / DT) as u32;
            self.carrot_blinker_state = 2;
            self.remote_lane = false;
            self.centerline_wrong_way_timer = 0.0;
            self.centerline_return_active = true;
            self.centerline_guard_cooldown = 10.0;
        }
    }

    fn freeway_pre_lane_direction(&self, input: &Input, enabled: bool, max_distance: f64) -> u8 {
        if !enabled || !input.lateral_active || max_distance <= 0.0 {
            return 0;
        }
        let Some(r) = &input.ev4 else {
            return 0;
        };
        if !r.controlled {
            return 0;
        }
        let atc_type = input.navigation.atc_type.as_str();
        if atc_type.ends_with(" canceled") {
            return 0;
        }
        let base = atc_type.strip_suffix(" prepare").unwrap_or(atc_type);
        let left = match base {
            "fork left" | "atc left" => true,
            "fork right" | "atc right" => false,
            _ => return 0,
        };
        if input.car.can_valid && r.known() {
            if r.lane == if left { 1 } else { r.count } {
                return 0;
            }
        } else if last_lane(if left { &self.left } else { &self.right }) {
            return 0;
        }
        let d = input.navigation.x_dist_to_turn;
        if !(d.is_finite() && d > 0.0 && d <= max_distance) {
            return 0;
        }
        if left { 1 } else { 2 }
    }

    fn city_pre_lane_direction(&mut self, input: &Input, enabled: bool, max_distance: f64) -> u8 {
        const CITY_PRE_LANE_MIN_DIST_M: f64 = 40.0;
        let turn = input.navigation.atc_type.as_str();
        let (left, prepare) = match turn {
            "turn left prepare" => (true, true),
            "turn right prepare" => (false, true),
            "turn left" => (true, false),
            "turn right" => (false, false),
            _ => {
                self.ev4.city_pre_lane_start = 0;
                return 0;
            }
        };
        let direction: u8 = if left { 1 } else { 2 };
        let Some(r) = &input.ev4 else {
            return 0;
        };
        let c = &input.car;
        let known = c.can_valid && r.known();
        let dist = input.navigation.x_dist_to_turn;
        let min_dist = if prepare { 0.0 } else { CITY_PRE_LANE_MIN_DIST_M };
        if !(enabled
            && max_distance > 0.0
            && known
            && !r.controlled
            && input.navigation.x_turn_info == i32::from(direction)
            && dist.is_finite()
            && dist > min_dist
            && dist <= max_distance
            && r.lane != if left { 1 } else { r.count })
        {
            return 0;
        }
        let lane = i16::from(r.lane);
        if (left && self.ev4.city_pre_lane_start < 0 && lane >= -self.ev4.city_pre_lane_start)
            || (!left && self.ev4.city_pre_lane_start > 0 && lane <= self.ev4.city_pre_lane_start)
        {
            return 0;
        }
        let side = if left { &self.left } else { &self.right };
        let blindspot = if left {
            c.left_blindspot
        } else {
            c.right_blindspot || r.rear_block[1]
        };
        let line_ok = if self.ev4_enabled && !left && r.lane < r.count {
            matches!(side.lane_line_info_raw, 10 | 15 | 20 | 25)
        } else {
            matches!(side.lane_line_info_raw, 10 | 15)
        };
        if !r.rear_available
            || blindspot
            || side.bsd_hold_counter != 0
            || side.side_object_detected
            || !side.lane_available
            || !side.lane_change_available
            || !line_ok
            || !crate::ev4::fresh_line(input)
            || !target_front_clear(input, usize::from(!left))
            || r.prohibited
            || c.steering_pressed
            || c.cruise_cancel_state
            || c.steer_fault_temporary
            || c.steer_fault_permanent
            || !c.drive
        {
            return 0;
        }
        direction
    }

    fn atc_blinker(
        &mut self,
        navigation: &Navigation,
        driver: u8,
        remote: Option<&str>,
        ev4: crate::ev4::Request,
        pre_lane: u8,
    ) -> (u8, bool) {
        let kind = navigation.atc_type.as_str();
        let tesla = self.tesla.enabled;
        let app = self.tesla.app_direction;
        let mut blinker = 0;
        if tesla && app != 0 {
            blinker = app;
        } else if self.carrot_lane_change_count > 0 {
            blinker = self.carrot_blinker_state;
        } else if !tesla && matches!(remote, Some("laneLeft" | "laneRight")) {
            self.carrot_lane_change_count = 4;
            self.carrot_blinker_state = if remote == Some("laneLeft") { 1 } else { 2 };
            self.remote_lane = true;
            blinker = self.carrot_blinker_state;
        } else if !tesla
            && navigation.command_index != self.carrot_cmd_index_last
            && navigation.command == "LANECHANGE"
        {
            self.carrot_cmd_index_last = navigation.command_index;
            // carrot took every argument other than "LEFT" (empty, CANCEL, a
            // typo) as a right lane change. Only LEFT/RIGHT request one; any
            // other argument is consumed without a request.
            let direction = match navigation.argument.as_str() {
                "LEFT" => 1,
                "RIGHT" => 2,
                _ => 0,
            };
            if direction != 0 {
                self.carrot_lane_change_count = 4;
                self.carrot_blinker_state = direction;
                self.remote_lane = false;
                blinker = direction;
            }
        } else if ev4.side != 0 {
            if self.atc_active != 2 {
                blinker = ev4.side;
                if !ev4.passing {
                    self.atc_active = 1;
                }
            }
        } else if matches!(kind, "turn left" | "turn right") {
            if self.atc_active != 2 {
                blinker = if kind == "turn left" { 1 } else { 2 };
                self.atc_active = 1;
                self.blinker_ignore = false;
            }
        } else if matches!(kind, "merge left" | "merge right") {
            // On-ramp merge (carrot-man, node-link ramp -> main line): one lane
            // change into the main line once its lane is beside the car. Silent
            // while the ramp has no lane on that side (the barrier or solid line
            // before the acceleration lane), and nothing after the change.
            if self.merge_done
                || no_lane_yet(if kind == "merge left" {
                    &self.left
                } else {
                    &self.right
                })
            {
                self.atc_active = 0;
            } else if self.atc_active != 2 {
                blinker = if kind == "merge left" { 1 } else { 2 };
                self.atc_active = 1;
            }
        } else if matches!(kind, "fork left" | "fork right" | "atc left" | "atc right") {
            // TMAP says this lane already keeps to the route (both lanes of an
            // overpass go straight, a right turn allowed from lanes 3-4): stay.
            if !self.ev4_enabled && navigation.in_route_lane() {
                self.atc_active = 0;
            } else if !self.ev4_enabled
                && matches!(kind, "atc left" | "atc right")
                && navigation.x_dist_to_turn > LAST_LANE_WAIT_M
                && no_lane_yet(if kind == "atc left" {
                    &self.left
                } else {
                    &self.right
                })
            {
                // No lane on that side yet (the last lane, or no lane-wide room
                // to the road edge even where a curb or parking line reads as
                // an outer line, 00000d0e 94 min) and still far from the
                // turn: nothing to change into yet. Blinking here waits for a
                // pocket that is not there; on the Hanam drive it blinked 75-190 m before a right
                // turn in a queue beside the curb (00000d0c 107-116 min). Wait
                // silently: a pocket that opens ends `no_lane_yet` and the
                // request resumes; within LAST_LANE_WAIT_M the request blinks
                // and waits for the pocket as before.
                self.atc_active = 0;
            } else if self.atc_active != 2 {
                blinker = if matches!(kind, "fork left" | "atc left") {
                    1
                } else {
                    2
                };
                self.atc_active = 1;
            }
        } else if pre_lane != 0 {
            if self.atc_active != 2 {
                blinker = pre_lane;
                self.atc_active = 1;
            }
        } else {
            self.atc_active = 0;
        }
        self.ev4.lamp_conflict = 0;
        if driver != 0 && blinker != 0 && driver != blinker {
            self.ev4.lamp_conflict = driver;
            blinker = 0;
            if !self.press_unmasked {
                self.atc_active = 2;
            }
        }
        if driver != 0
            && self.vetoed_pulse_frames > 0
            && self.vetoed_pulse_side != 0
            && driver != self.vetoed_pulse_side
        {
            self.ev4.lamp_conflict = driver;
        }
        let mut enabled = matches!(blinker, 1 | 2);
        if tesla && app != 0 && !matches!(self.lane_change_state, State::Off | State::PreLaneChange)
        {
            // The FSM now owns execution: keep the side for torque cancel only.
            enabled = false;
        }
        if driver == 0 && self.atc_active != 2 {
            self.blinker_ignore = false;
        }
        if self.blinker_ignore {
            blinker = 0;
            enabled = false;
        }
        if self.atc_type != kind {
            self.turn_near_open = false;
            self.turn_stop_seen = None;
            self.turn_stop_lost = 0.0;
        }
        if self.atc_type != kind && !(tesla && app != 0) {
            enabled = false;
            self.pocket_done = false;
            self.merge_done = false;
            self.atc_cancels = 0;
        }
        self.atc_type.clone_from(&navigation.atc_type);
        (blinker, enabled)
    }

    /// Only an observed yellow is a veto. Neither shape nor display memory is a control input.
    pub fn set_lane_colors(&mut self, colors: Option<[Option<&'static str>; 2]>) {
        self.lane_colors = colors;
    }

    fn recognised_yellow(&mut self, input: &Input) -> [bool; 2] {
        let now = input.indicator.now;
        let changing = input.car.left_blinker
            || input.car.right_blinker
            || self.lane_change_state != State::Off;
        if self.crossing.since >= 0. || self.lane_colors.is_none() {
            self.yellow_seen = [None; 2];
        }
        let colors = self.lane_colors.take().unwrap_or_default();
        std::array::from_fn(|side| {
            let seen = &mut self.yellow_seen[side];
            match colors[side] {
                Some("yellow") => *seen = Some(now),
                Some("white") => *seen = None,
                _ => (),
            }
            let live = seen.is_some_and(|t| (0.0..=5.).contains(&(now - t)));
            if !live {
                *seen = None;
            } else if changing {
                *seen = Some(now);
            }
            let raw = [input.car.left_lane_line, input.car.right_lane_line][side];
            live && self.config.line_check == 0 && raw.div_euclid(10) == 0
        })
    }

    fn sides(&mut self, input: &Input, yellow: [bool; 2]) {
        let model = &input.model;
        for (index, side) in [&mut self.left, &mut self.right].into_iter().enumerate() {
            let (outer, current) = if index == 0 { (0, 1) } else { (3, 2) };
            side.update_geometry(
                &model.lane_lines[outer],
                model.lane_line_probs[outer],
                &model.lane_lines[current],
                &model.road_edges[index],
                model.lane_line_probs[current],
            );
            let (line, blindspot) = if index == 0 {
                (input.car.left_lane_line, input.car.left_blindspot)
            } else {
                (input.car.right_lane_line, input.car.right_blindspot)
            };
            side.update_line(line);
            if let Some(r) = input.ev4.as_ref() {
                let front = r.front[index];
                side.rear.update(
                    input.car.v_ego,
                    r.rear[index],
                    r.rear_lateral[index],
                    r.vision_blind[index] || front > 0. && front < 7.,
                    self.config.bsd < 0,
                );
            }
            side.update_obstacles(
                input.car.v_ego,
                &input.leads[index],
                blindspot,
                self.config.bsd < 0,
                &input.objects[index],
            );
            let line_allowed = if self.config.line_check >= 1 {
                matches!(side.lane_line_info_mod, 0 | 5)
            } else {
                side.lane_line_info_raw.div_euclid(10) != 2
                    || self.ev4_enabled
                        && matches!(side.lane_line_info_raw, 20 | 25)
                        && input.ev4.as_ref().is_some_and(|r| {
                            let known = input.car.can_valid && r.known();
                            if index == 0 {
                                r.controlled && known && r.lane > 1
                            } else {
                                r.controlled || known && r.lane < r.count
                            }
                        })
            };
            side.compute_available(line_allowed && !yellow[index], self.config.bsd < 0);
            side.update_triggers();
        }
        self.lane_change_available_left = self.left.lane_change_available;
        self.lane_change_available_right = self.right.lane_change_available;
    }

    pub fn update(
        &mut self,
        input: &Input,
        mut config: impl FnMut() -> Config,
        mut command: impl FnMut(bool) -> Option<String>,
    ) -> Result<u8, InvalidModel> {
        input.validate()?;
        self.frame = self.frame.wrapping_add(1);
        self.noo_line_blocked = false;
        self.noo_turn_held = false;
        if self.frame.is_multiple_of(100) {
            self.config = config();
        } else if self.frame == 1 {
            // Overtake, keep-right, and navigation settings load at startup.
            // Generic lane and kick options load on frame 100.
            self.config.ev4 = config().ev4;
            self.config.ev4.kick_model = false;
        }
        self.update_indicators(input);
        self.carrot_lane_change_count = self.carrot_lane_change_count.saturating_sub(1);
        self.vetoed_pulse_frames = self.vetoed_pulse_frames.saturating_sub(1);
        self.lane_change_delay = maximum(0.0, self.lane_change_delay - DT);
        let car = &input.car;
        let below_speed = car.v_ego < MIN_SPEED;
        let trailer = car.trailer_connected;
        let yellow = self.recognised_yellow(input);
        self.sides(input, yellow);
        self.display_position
            .estimate(input, [&self.left, &self.right], input.lane_observation);
        if trailer {
            self.left.lane_change_available = false;
            self.right.lane_change_available = false;
            self.lane_change_available_left = false;
            self.lane_change_available_right = false;
            self.auto_lane_change_enable = false;
            self.next_lane_change = false;
            self.desire_log = "TRAILER:MANEUVER_BLOCKED".to_owned();
        }
        self.turn_desire_state = input.model.desire_state[1] + input.model.desire_state[2] > 0.1;
        // carrot ended the turn desire once the wheel passed 80 deg and the model's
        // turn rate eased. A 90 deg junction at 20-30 km/h passes 80 deg early, so it
        // cut the desire mid-turn and the model straightened (2026-11-27 drives): it
        // now waits for the turn hold's end (turn_done).
        if self.maneuver_type == Maneuver::Turn
            && (self.ev4_enabled || self.turn_done(input))
            && car.steering_angle_deg.abs() > 80.0
            && input.model.orientation_rate_z[15].abs() < input.model.orientation_rate_z[5].abs()
        {
            self.turn_disable_count = 200;
        } else {
            self.turn_disable_count = self.turn_disable_count.saturating_sub(1);
        }
        let raw_lamps = u8::from(car.left_blinker) + 2 * u8::from(car.right_blinker);
        let physical_press = self.driver_lever_press(car);
        let press_side =
            self.driver_press
                .update(physical_press, car.blinker_lever, self.lane_change_state);
        // The driver's own press is not hidden by the comma keeping its lamp
        // lit. Only for a lane change at lane-change speed: a masked lamp never
        // asks for a turn (below) and never cancels ATC for good (atc_blinker).
        let filtered = self.boundary_indicator.filter_lamp(raw_lamps);
        self.press_unmasked =
            filtered == 0 && press_side != 0 && raw_lamps == press_side && !below_speed;
        let lamp = if self.press_unmasked {
            press_side
        } else {
            filtered
        };
        // carrot 6393f9518: on a Kick car the verified lever, not the masked
        // lamp, says what the driver asked for while the lamp is owned.
        let driver_input_valid = !self.kick_supported || (input.indicator.valid && car.can_valid);
        let kick_masked = self.kick_supported && self.boundary_indicator.blocked != 0;
        let mut driver = if self.tesla.enabled || kick_masked {
            let driver_lamps = if self.kick_supported { raw_lamps } else { lamp };
            self.tesla_driver(car, lamp, driver_lamps, driver_input_valid)
        } else {
            if self.kick_supported {
                self.tesla.manual_direction = 0;
                self.tesla.manual_grace = 0.;
                self.tesla.driver_counts = Some(car.stalk_counts);
            }
            lamp
        };
        let previous_state = self.lane_change_state;
        let (highway_distance, city_distance) = if self.config.ev4.pre_lane {
            (
                f64::from(self.config.ev4.pre_lane_distance.clamp(0, 3500)),
                f64::from(self.config.ev4.city_pre_lane_distance.clamp(0, 1000)),
            )
        } else {
            (0.0, 0.0)
        };
        let atc_controlled = input.ev4.as_ref().is_some_and(|r| r.controlled);
        let pre_lane_enabled = if atc_controlled {
            highway_distance > 0.0
        } else {
            city_distance > 0.0
        };
        let city_signal_enabled = self
            .indicator_config
            .city_signal
            .or(self.config.ev4.city_signal)
            .unwrap_or(self.ev4_enabled && self.config.ev4.kick_model);
        let city_side = self.ev4.city.cue(
            input,
            city_signal_enabled,
            city_distance > 0.0,
            city_distance,
        );
        let (disp_lane, disp_count, disp_sensor, disp_conf) = self.display_lane_position();
        let sensor_pos = if self.ev4_enabled {
            self.ev4.lane_position()
        } else {
            (disp_lane, disp_count, if disp_sensor { disp_conf } else { 0 })
        };
        let ev4_late = self.ev4_enabled
            && input.indicator.navigation_valid
            && matches!(previous_state, State::Off | State::PreLaneChange)
            && input
                .ev4
                .as_ref()
                .is_some_and(|r| crate::ev4::route::ev4_late_atc_move(r, input, self.next_lane_change));
        let lane_satisfied = self
            .ev4
            .hold_route_lane(input, previous_state, self.ev4_enabled, sensor_pos)
            || ev4_late;
        let allow_tbt_lane = !(lane_satisfied
            || city_side != 0
            || self.ev4.city.pending()
            || self.ev4.city.blocked_direction() != 0);
        // An admitted native TBT signal or an explicit remote tap is
        // intentional input, unlike manual/model/low-speed indication: it needs
        // the real lamp and a neutral, valid driver lever; ordinary lane, BSD,
        // torque and FSM admission still follows (carrot bd6e53745, 40d6e529a).
        self.tbt_lane_input = false;
        let requested = if self.bluetooth_lane_signal != 0 {
            self.bluetooth_lane_signal
        } else if allow_tbt_lane && self.tbt_lane_signal {
            2
        } else {
            0
        };
        if requested != 0
            && driver_input_valid
            && raw_lamps == requested
            && driver == 0
            && self.tesla.manual_direction == 0
            && car.v_ego >= MIN_SPEED
            && (self.bluetooth_lane_signal != 0 || !car.steering_pressed)
            && car.blinker_lever == 0
            && car.turn_signal_driver_valid
            && car.turn_signal_driver_direction == 0
        {
            driver = requested;
            self.tbt_lane_input = self.tbt_lane_signal && self.bluetooth_lane_signal == 0;
        }
        let mut driver_changed = driver != self.driver_blinker_state;
        self.driver_blinker_state = driver;
        let mut driver_enabled = matches!(driver, 1 | 2) && self.config.need_torque >= 0;
        let previously_crossed = self.crossing.since >= 0.;
        let physical_stalk_press = self.stalk_press(car, driver_input_valid);
        let stalk_press = if (self.kick_supported && car.turn_signal_driver_valid)
            || (physical_press != 0 && physical_press == physical_stalk_press)
        {
            physical_stalk_press
        } else {
            self.boundary_indicator.filter_lamp(physical_stalk_press)
        };
        let lever = car.blinker_lever;
        const DOUBLE_TAP_S: f64 = 0.3;
        if stalk_press != 0 {
            if stalk_press == self.last_press_side
                && lever != crate::lever::LEVER_LATCHED
                && self.last_press_frame.is_some_and(|prev| {
                    self.frame.saturating_sub(prev) as f64 * DT <= DOUBLE_TAP_S + 1e-6
                })
            {
                self.double_tap_side = stalk_press;
            }
            self.last_press_side = stalk_press;
            self.last_press_frame = Some(self.frame);
        }
        if self.ev4_enabled
            && self.ev4.mask_bsd_echo(
                input,
                driver,
                driver_changed,
                physical_stalk_press,
                stalk_press,
            )
        {
            driver = 0;
            driver_enabled = false;
            driver_changed = false;
        }
        if self.ev4_enabled
            && self.ev4.fork_cancel.mask_lamp(
                input,
                driver,
                physical_stalk_press,
                input.indicator.commanded_lamps,
            )
        {
            driver = 0;
            driver_enabled = false;
            driver_changed = false;
        }
        let forced_turn = self.lever_forced_turn.update(lever, car.blinker_lamp);
        if self.lever_wait.update(
            self.config.lever_wait,
            stalk_press,
            lever,
            driver,
            self.lane_change_state,
            self.config.delay_tenths * 0.1,
        ) {
            // One-touch request timed out: ignore the lamp until it goes dark.
            driver_enabled = false;
            driver_changed = false;
        }
        let mut lever_decided_turn = false;
        self.turn_near_wait = 0;
        // A remote lane change is the driver's explicit request: it is taken
        // from walking pace (POCKET_MIN_SPEED) and, below MIN_SPEED, starts
        // only under the turn-pocket conditions (`remote_low` below).
        let mut remote = command(
            input.lateral_active && car.can_valid && car.v_ego >= POCKET_MIN_SPEED && !trailer,
        );
        // Separate authenticated voice intent: never synthesize remote events,
        // steering torque or a lamp acknowledgement; all FSM gates remain.
        let now = input.indicator.now;
        let assistant_direction = {
            let voice_side = self.assistant.active.as_ref().map(|a| a.direction.as_str());
            let opposite_torque = car.steering_pressed
                && match voice_side {
                    Some("left") => car.steering_torque < 0.,
                    Some("right") => car.steering_torque > 0.,
                    _ => false,
                };
            let owned = !self.assistant.signal_id().is_empty();
            let raw_lamps = u8::from(car.left_blinker) | (u8::from(car.right_blinker) << 1);
            let expected = if owned {
                if voice_side == Some("left") {
                    1
                } else {
                    2
                }
            } else {
                0
            };
            if owned
                && raw_lamps != 0
                && raw_lamps != expected
                && !(lever != 0 || physical_stalk_press != 0)
            {
                // Unexplained opposite/hazard feedback must not re-enter as a driver request.
                self.boundary_indicator.own(now, raw_lamps);
                self.own_lamp_solo = false;
                driver = 0;
                driver_changed = false;
                driver_enabled = false;
            }
            let lever_input = lever != 0 || physical_stalk_press != 0;
            let signal_driver_busy = !self.tesla.enabled
                && ((raw_lamps != 0 && raw_lamps != expected)
                    || (lever_input && !self.assistant.own_tap(now, car)));
            let nav = &input.navigation;
            let side_state =
                |side: &SideState, blindspot: bool| crate::indicator::assistant::SideState {
                    available: side.lane_change_available && side.lane_change_available_geom,
                    blindspot: (blindspot && !side.rear.receding)
                        || side.bsd_hold_counter != 0
                        || side.side_object_detected,
                };
            let state = crate::indicator::assistant::State {
                valid: input.indicator.assistant_valid
                    && car.can_valid
                    && !car.vehicle_sensors_invalid,
                lateral_active: input.lateral_active,
                drive: car.drive,
                trailer,
                speed: car.v_ego,
                phase: match self.lane_change_state {
                    State::Off => "off",
                    State::PreLaneChange => "preLaneChange",
                    State::Starting => "laneChangeStarting",
                    State::Finishing => "laneChangeFinishing",
                },
                driver_busy: driver_enabled || stalk_press != 0 || opposite_torque,
                indicator_driver_busy: signal_driver_busy,
                driver_override: stalk_press != 0
                    || opposite_torque
                    || (owned && signal_driver_busy),
                other_request: remote.is_some()
                    || self.desire_disable_count != 0
                    || self.turn_desire_state
                    || self.turn_direction != 0
                    || !matches!(
                        nav.atc_type.as_str(),
                        "" | "none" | "none prepare" | "straight" | "straight prepare"
                    )
                    || (nav.command == "LANECHANGE"
                        && nav.command_index != self.carrot_cmd_index_last),
                left: side_state(&self.left, car.left_blindspot),
                right: side_state(&self.right, car.right_blindspot),
            };
            let (direction, cancel) = self.assistant.before(now, &state);
            if cancel {
                self.carrot_lane_change_count = 0;
                self.tesla.app_direction = 0;
                if self.lane_change_state == State::PreLaneChange {
                    self.lane_change_state = State::Off;
                    self.lane_change_direction = 0;
                }
            }
            if let Some(d) = &direction {
                remote = Some(if d == "left" { "laneLeft" } else { "laneRight" }.to_owned());
            }
            direction
        };
        if self.tesla.enabled {
            self.tesla_app_request(input, remote.as_deref(), driver, stalk_press);
        }
        let physical_driver = driver_enabled
            && (physical_stalk_press != 0
                || lever != 0
                || car.turn_signal_driver_valid && car.turn_signal_driver_direction == driver);
        let mut city_checked = false;
        let veto_overtake =
            self.ev4
                .veto_auto_overtake(input, &self.config.ev4, self.ev4_enabled);
        let risk_veto = self.ev4_enabled
            && self.ev4.guard(
                input,
                [&self.left, &self.right],
                previous_state,
                self.lane_change_direction,
                previously_crossed,
                physical_driver || stalk_press != 0 || remote.is_some(),
                veto_overtake,
                self.config.ev4.pass || self.config.ev4.keep_right_time > 0,
            );
        if veto_overtake != 0 || risk_veto {
            if self.carrot_lane_change_count > 0 && self.carrot_blinker_state != 0 {
                self.vetoed_pulse_side = self.carrot_blinker_state;
                self.vetoed_pulse_frames = self.carrot_lane_change_count;
                self.carrot_lane_change_count = 0;
            } else if veto_overtake != 0 {
                self.vetoed_pulse_side = veto_overtake;
                self.vetoed_pulse_frames =
                    ((self.config.delay_tenths * 0.1 + 0.5) / DT).floor().max(10.) as u32;
            }
        }
        let cmd_busy = remote.is_some()
            || self.carrot_lane_change_count > 0
            || self.desire_disable_count > 0
            || (input.navigation.command == "LANECHANGE"
                && input.navigation.command_index != self.carrot_cmd_index_last);
        let ev4 = if self.ev4_enabled {
            let busy = driver_enabled || stalk_press != 0 || cmd_busy;
            self.ev4.update(
                input,
                &self.config,
                [&self.left, &self.right],
                self.lane_change_state,
                busy,
                self.turn_desire_state,
            )
        } else {
            self.ev4.update_non_ev4_with_direction(
                input,
                &self.config,
                [&self.left, &self.right],
                self.lane_change_state,
                self.lane_change_direction,
                driver_enabled,
                driver,
                stalk_press,
                cmd_busy,
                self.turn_desire_state,
                previously_crossed,
            )
        };
        self.ev4.update_city_dashed(input, self.ev4_enabled);
        self.update_centerline_return_guard(
            input,
            below_speed,
            trailer,
            driver_enabled,
            stalk_press,
            remote.as_deref(),
        );
        let mut non_ev4_freeway_pre_dir = if !self.ev4_enabled {
            self.freeway_pre_lane_direction(input, pre_lane_enabled, highway_distance)
        } else {
            0
        };
        let mut city_direction = self.city_pre_lane_direction(
            input,
            pre_lane_enabled
                && input.indicator.navigation_valid
                && input.lateral_active
                && !below_speed
                && !trailer
                && !driver_enabled,
            city_distance,
        );
        let mut pre_lane_direction = if city_direction != 0 {
            city_direction
        } else {
            non_ev4_freeway_pre_dir
        };
        if lane_satisfied
            && self.atc_active != 2
            && !matches!(input.navigation.atc_type.as_str(), "turn left" | "turn right")
        {
            pre_lane_direction = 0;
            city_direction = 0;
            non_ev4_freeway_pre_dir = 0;
        }
        let pre_lane_earlier_exit = pre_lane_direction != 0
            && input
                .ev4
                .as_ref()
                .is_some_and(|r| r.earlier_exit(input.navigation.x_dist_to_turn, pre_lane_direction));
        if pre_lane_earlier_exit
            || !input.indicator.navigation_valid
            || trailer
            || driver_enabled
        {
            pre_lane_direction = 0;
            city_direction = 0;
            non_ev4_freeway_pre_dir = 0;
        }
        let (atc, atc_enabled) = self.atc_blinker(
            &input.navigation,
            driver,
            remote.as_deref(),
            ev4,
            pre_lane_direction,
        );
        let lever_side = if physical_stalk_press != 0 {
            physical_stalk_press
        } else if car.turn_signal_driver_valid {
            car.turn_signal_driver_direction
        } else {
            0
        };
        if matches!(lever_side, 1 | 2) && lever_side != self.vetoed_pulse_side {
            self.vetoed_pulse_frames = 0;
        }
        if self.ev4_enabled || self.vetoed_pulse_frames > 0 || self.ev4.unverified_lamp != 0 {
            self.ev4
                .verify_lamp(input, driver, physical_stalk_press, stalk_press);
        }
        self.ev4.city.clear_blocked_if_changed(input);
        let ev4_automatic = ev4.side != 0 && atc_enabled && !driver_enabled && atc == ev4.side;

        if assistant_direction.is_some() {
            // Voice intent travels as a synthesized remote event; it has its
            // own admission and lamp, so it is not a Bluetooth request.
            self.remote_lane = false;
        }
        let mut enabled = driver_enabled || atc_enabled;
        let blinker = if driver_enabled { driver } else { atc };
        let side = match blinker {
            1 => Some(&self.left),
            2 => Some(&self.right),
            _ => None,
        };
        let stock_last_lane = car.can_valid
            && input.ev4.as_ref().is_some_and(|r| {
                r.known()
                    && match blinker {
                        1 => r.lane == 1,
                        2 => r.lane == r.count,
                        _ => false,
                    }
            });
        // Preparation stays active during execution even after the one-shot request is consumed.
        let freeway_pre = self.ev4_enabled
            && atc_enabled
            && !driver_enabled
            && atc != 0
            && !ev4.passing
            && ev4.side == atc
            && self.ev4.prepare_direction == atc;
        let non_ev4_freeway_pre_move = !self.ev4_enabled
            && atc_enabled
            && !driver_enabled
            && self.tesla.app_direction == 0
            && self.carrot_lane_change_count == 0
            && non_ev4_freeway_pre_dir != 0
            && atc == non_ev4_freeway_pre_dir;
        let city_pre_lane_move = atc_enabled
            && !driver_enabled
            && self.tesla.app_direction == 0
            && self.carrot_lane_change_count == 0
            && city_direction != 0
            && atc == city_direction;
        let non_ev4_pre_lane_move = non_ev4_freeway_pre_move || city_pre_lane_move;
        let atc_pre_lane_move = freeway_pre || non_ev4_freeway_pre_move || city_pre_lane_move;
        let atc_requested = atc_enabled
            && self.tesla.app_direction == 0
            && matches!(
                self.atc_type.as_str(),
                "fork left"
                    | "fork right"
                    | "atc left"
                    | "atc right"
                    | "merge left"
                    | "merge right"
            );
        // 목적지 자동 주행: carrot 은 좌측 ATC 차선 변경과 연속 차선 변경에 핸들 밀기를
        // 요구했다. ATC 차선 변경은 좌우·연속 모두 운전자 깜박이와 같은 안전 조건
        // (차선 형상, 옆 차, 사각지대, 대기 시간)만 보고 스스로 시작한다.
        let atc_only = atc_requested && !driver_enabled;
        if self.ev4_enabled {
            let nav_request = self.carrot_lane_change_count == 0
                && atc_enabled
                && (atc == self.ev4.prepare_direction
                    || matches!(
                        self.atc_type.as_str(),
                        "fork left" | "fork right" | "atc left" | "atc right"
                    ));
            self.ev4
                .update_oem_hold(input, if nav_request { atc } else { 0 });
        }
        // Turn pocket: navigation asks for the lane toward a turn ("atc left/
        // right", never a fork or a driver's lever). A pocket behind centre-line
        // bollards only opens just before the junction, usually while the car
        // slows for it; carrot cancelled the request below MIN_SPEED and the
        // turn was missed (route 00000ccb, 단계사거리, cancelled at 29 km/h).
        // Such a request now waits below MIN_SPEED and may start there once
        // `pocket_start_allowed`.
        let pocket = !self.ev4_enabled
            && atc_only
            && matches!(self.atc_type.as_str(), "atc left" | "atc right");
        // A Bluetooth remote lane change below MIN_SPEED: always a lane change
        // (never the low-speed turn guess), started like a turn pocket.
        let remote_low = self.remote_lane
            && below_speed
            && !driver_enabled
            && !self.tesla.enabled
            && self.carrot_lane_change_count > 0
            && atc_enabled
            && atc == self.carrot_blinker_state;
        // Automatic ATC lane changes into a lane that already exists need the car's
        // blind-spot sensing, seen working on that side this drive: carrot left them
        // to the driver's nudge, and some cars report no BSD and no side radar at all
        // (Ioniq PHEV logs, 2026-11-27). Until then the driver's nudge starts them,
        // as before; a pocket opening beside the last lane still starts by itself.
        // AtcLaneChangeNoBsd lets a car without BSD start them by itself anyway.
        let vehicle_ready = car.can_valid
            && car.driving_gear
            && !car.vehicle_sensors_invalid
            && car.v_ego.is_finite()
            && car.v_ego >= 0.;
        if vehicle_ready {
            self.bsd_seen[0] |= car.left_blindspot;
            self.bsd_seen[1] |= car.right_blindspot;
        }
        // To the left only by itself when TMAP shows a route lane to the left
        // of the car: on an undivided road the lane beyond the left line
        // may be the oncoming one, and without the line's colour the model's
        // road edge counts it (00000cf5 segment 83: an "atc left" began from the
        // lane beside the double yellow line, TMAP said lane 1 of 2). Without
        // that, the driver's nudge starts it, as carrot did (c97e48f1); a pocket
        // opening there (pocket_request, auto_trigger) still starts by itself.
        // A ramp has no oncoming lane: its merge goes left by itself.
        let left_guided = blinker != 1
            || self.atc_type.starts_with("merge")
            || input.navigation.route_lane_left();
        let hold_route_lane = !driver_enabled
            && self.carrot_lane_change_count == 0
            && if self.ev4_enabled {
                self.ev4
                    .hold_route_lane(input, previous_state, true, self.ev4.lane_position())
                    || ev4_late
            } else {
                lane_satisfied
            };
        if self.ev4_enabled {
            let tracking = atc_only
                && !self.next_lane_change
                && self.lane_change_state == State::PreLaneChange
                && self.desire_disable_count == 0;
            let short_ok = self.carrot_lane_change_count == 0
                && physical_stalk_press == 0
                && lever == 0
                && self.lane_change_delay == 0.;
            self.ev4.observe_exit_with_short(
                input,
                side.filter(|_| tracking),
                blinker,
                self.lane_change_delay == 0.,
                hold_route_lane,
                short_ok,
            );
        }
        let short_ready = self.ev4_enabled && self.ev4.short_exit_ready(input, hold_route_lane);
        let atc_auto = if self.ev4_enabled {
            (atc_only || freeway_pre)
                && !hold_route_lane
                && (self.ev4.dashed_ready(blinker) || short_ready)
                && (!self.next_lane_change || self.atc_repeat_crossed)
        } else {
            atc_only
                && !hold_route_lane
                && left_guided
                && (self.config.atc_without_bsd
                    || match blinker {
                        1 => self.bsd_seen[0],
                        2 => self.bsd_seen[1],
                        _ => false,
                    })
        };
        let right_atc_lane_change = atc_only
            && blinker == 2
            && matches!(self.atc_type.as_str(), "fork right" | "atc right");
        let city_atc_auto =
            pre_lane_enabled && atc_only && !atc_controlled && !atc_pre_lane_move;
        let city_dashed_ok = side.is_some() && self.ev4.city_line_ready(now, blinker);
        let non_ev4_left_auto = !self.ev4_enabled && atc_only && blinker == 1 && pre_lane_enabled;
        let target_idx = usize::from(blinker == 2);
        let atc_inputs_clear = (right_atc_lane_change || non_ev4_pre_lane_move || non_ev4_left_auto)
            && !hold_route_lane
            && side.is_some_and(|side| {
                self.lane_change_state == State::PreLaneChange
                    && self.config.need_torque == 0
                    && (!self.next_lane_change || self.atc_repeat_crossed)
                    && input.indicator.valid
                    && input.indicator.assistant_valid
                    && (!non_ev4_pre_lane_move || input.indicator.navigation_valid)
                    && input.lateral_active
                    && car.can_valid
                    && !trailer
                    && !car.vehicle_sensors_invalid
                    && car.v_ego.is_finite()
                    && !below_speed
                    && !car.steering_pressed
                    && self.desire_disable_count == 0
                    && !car.cruise_cancel_state
                    && car.drive
                    && !car.steer_fault_temporary
                    && !car.steer_fault_permanent
                    && crate::ev4::fresh_line(input)
                    && side.lane_change_available
                    && side.bsd_hold_counter == 0
                    && !side.side_object_detected
                    && ![car.left_blindspot, car.right_blindspot][target_idx]
                    && input.ev4.as_ref().is_none_or(|r| {
                        !r.prohibited
                            && r.rear_available
                            && !r.rear_block[target_idx]
                            && !r.oem_blind[target_idx]
                    })
                    && target_front_clear(input, target_idx)
            });
        // Only known white/blue dashed and inner-dashed lines qualify for continuous retry.
        let atc_dashed_clear = (!self.ev4_enabled || city_pre_lane_move)
            && atc_inputs_clear
            && side.is_some_and(|side| matches!(side.lane_line_info_raw, 10 | 15 | 30 | 35));
        if !(0.0..=0.15).contains(&(now - self.atc_dashed_time)) {
            self.atc_dashed_count = 0;
            self.ev4.ramp_open_count = 0;
        }
        let ramp_clear = !hold_route_lane
            && self.ev4_enabled
            && right_atc_lane_change
            && self.atc_type == "fork right"
            && self.lane_change_state == State::PreLaneChange
            && self.config.need_torque == 0
            && !self.next_lane_change
            && !atc_pre_lane_move
            && self.carrot_lane_change_count == 0
            && physical_stalk_press == 0
            && lever == 0
            && self.desire_disable_count == 0
            && self.lane_change_delay == 0.
            && self.auto_lane_change_enable
            && input.indicator.valid
            && input.indicator.assistant_valid
            && input.indicator.navigation_valid
            && input.lateral_active
            && car.can_valid
            && !trailer
            && !car.vehicle_sensors_invalid
            && car.v_ego.is_finite()
            && !below_speed
            && !car.steering_pressed
            && !car.cruise_cancel_state
            && car.drive
            && !car.steer_fault_temporary
            && !car.steer_fault_permanent
            && crate::ev4::fresh_line(input)
            && !car.right_blindspot
            && now >= self.ev4.oem_until(1)
            && target_front_clear(input, 1)
            && side.is_some_and(|side| {
                last_lane(side)
                    && side.lane_line_info_raw == 12
                    && side.bsd_hold_counter == 0
                    && !side.side_object_detected
                    && !side.rear.far_blocked()
                    && !side.rear.ttc_blocked()
            })
            && input.ev4.as_ref().is_some_and(|r| {
                r.isolated_right_fork
                    && r.stock
                    && input.navigation.x_turn_info == 4
                    && (1..=60).contains(&r.road_limit_speed)
                    && r.cruise
                    && !r.controlled_access_or_motorway
                    && !r.prohibited
                    && r.rear_available
                    && !r.rear_block[1]
                    && !r.oem_blind[1]
                    && !(r.known() && r.lane < r.count)
                    && input.navigation.x_dist_to_turn > 0.
                    && (input.navigation.x_dist_to_turn - r.junction_distance).abs() <= 15.
                    && r.junction_distance > 0.
                    && r.junction_distance <= 35.0_f64.min(car.v_ego * 1.7)
                    && !r.earlier_exit(input.navigation.x_dist_to_turn, 2)
                    && self.ev4.previous_crossed(r, 2)
            });
        let ramp_ready = side.is_some_and(|s| self.ev4.update_ramp_opening(input, s, ramp_clear));
        self.atc_dashed_time = now;
        self.atc_dashed_count = if atc_dashed_clear {
            self.atc_dashed_count.saturating_add(1)
        } else {
            0
        };
        let atc_dashed_ready = self.atc_dashed_count > 4 || short_ready;
        let pocket_blindspot = match blinker {
            1 => car.left_blindspot,
            2 => car.right_blindspot,
            _ => false,
        };
        // 회전 단계(turn left/right)에서 회전 쪽에 포켓차로가 열리면 회전 desire 보다
        // 먼저 한 번 옮긴다. carrot 은 이 단계에서 직진 차로에 남은 채 회전했다.
        let pocket_request = !self.ev4_enabled && atc_enabled
            && !driver_enabled
            && !trailer
            && !self.pocket_done
            && self.tesla.app_direction == 0
            && matches!(self.atc_type.as_str(), "turn left" | "turn right")
            // Not inside the junction: the road edge vanishes at the crosswalk and
            // read as a pocket opening, and a lane change began during a right
            // turn 21 m from its point (00000cf5 segment 52).
            && input.navigation.x_dist_to_turn >= POCKET_TURN_MIN_DIST
            && side.is_some_and(|side| {
                side.edge_available
                    && (side.lane_available_trigger || side.lane_appeared)
                    && side.lane_change_available
            })
            && !pocket_blindspot;
        let retry_blocked =
            atc_only && side.is_some_and(|side| !matches!(side.lane_line_info_mod, 0 | 5));
        let mut auto_trigger = false;
        if let Some(side) = side.filter(|_| enabled && !trailer) {
            auto_trigger = if ev4_automatic && ev4.passing
                || non_ev4_pre_lane_move
                || self.carrot_lane_change_count > 0
                || (self.tesla.enabled && self.tesla.app_direction != 0)
            {
                side.lane_change_available
            } else {
                self.auto_lane_change_enable
                    && side.edge_available
                    && (side.lane_available_trigger || side.lane_appeared)
                    && !side.side_object_detected
                    && side.bsd_hold_counter == 0
            };
            self.desire_log = format!(
                "{}:ALC={}, ",
                side.name,
                if self.auto_lane_change_enable {
                    "True"
                } else {
                    "False"
                }
            );
        } else {
            self.auto_lane_change_enable = false;
            self.next_lane_change = false;
        }
        // The fork cue may already say "canceled" when modeld samples the
        // driver's countersteer. The live blinker side is then gone. Use the
        // executing ATC maneuver's direction, never a new lamp, for this veto.
        let mut cancel_atc_change = false;
        if self.atc_lane_change && matches!(previous_state, State::Starting | State::Finishing) {
            let left = self.lane_change_direction == 1;
            let right = self.lane_change_direction == 2;
            cancel_atc_change = (left && self.atc_type == "fork left canceled")
                || (right && self.atc_type == "fork right canceled")
                || (car.steering_pressed
                    && ((left && car.steering_torque < 0.0)
                        || (right && car.steering_torque > 0.0)));
        }
        if risk_veto {
            cancel_atc_change |= self.atc_lane_change;
        }
        if cancel_atc_change {
            self.atc_active = 2;
            self.blinker_ignore = true;
            self.atc_dashed_count = 0;
            self.atc_repeat_crossed = false;
            self.next_lane_change = false;
            self.lane_change_ll_prob = 1.0;
        }
        let blocked = risk_veto
            || cancel_atc_change
            || veto_overtake != 0
            || !input.lateral_active
            || self.lane_change_timer > 10.0
            || trailer
            || self.desire_disable_count > 0;
        // Input::validate guarantees at least 16 samples. A missing yaw
        // measurement must not poison the integrated angle across frames.
        let turn_allowed = !blocked
            && vehicle_ready
            && self.enable_turn_desires
            && self.turn_disable_count == 0
            && [0_usize, 5, 10, 15]
                .into_iter()
                .all(|i| input.model.orientation_rate_z[i].is_finite());
        if risk_veto {
            self.double_tap_side = 0;
            self.lane_change_ll_prob = 1.0;
        }
        if veto_overtake != 0 {
            self.blinker_ignore = true;
            self.lane_change_ll_prob = 1.0;
            if self.ev4_enabled {
                self.ev4
                    .fork_cancel
                    .oppose(input, self.driver_blinker_state);
            }
        }
        if blocked {
            self.lane_change_state = State::Off;
            self.lane_change_direction = 0;
            self.turn_direction = 0;
            self.maneuver_type = Maneuver::None;
        } else {
            let mut new_type = match side.filter(|_| enabled) {
                Some(side) => classify(
                    input,
                    side,
                    self.turn_desire_state,
                    &self.atc_type,
                    self.maneuver_type,
                    self.ev4_enabled,
                ),
                None => Maneuver::None,
            };
            if (self.tesla.enabled && self.tesla.app_direction != 0)
                || remote_low
                || pocket_request
                || non_ev4_pre_lane_move
            {
                new_type = Maneuver::LaneChange;
            }
            if self.assistant.active.as_ref().is_some_and(|a| !a.began)
                && new_type != Maneuver::LaneChange
            {
                self.assistant.publish(now, "rejected", "not_a_lane_change");
                self.carrot_lane_change_count = 0;
                self.tesla.app_direction = 0;
                enabled = false;
                new_type = Maneuver::None;
            }
            // BlinkerLatchedTurn: the driver's lever replaces the speed/lane-line guess.
            let (lever_type, lever_undecided) = if driver_enabled && side.is_some() {
                lever_maneuver(lever, car.v_ego, self.config.latched_turn, forced_turn)
            } else {
                (None, false)
            };
            match lever_type {
                Some(LeverChoice::Turn) => new_type = Maneuver::Turn,
                Some(LeverChoice::LaneChange) => new_type = Maneuver::LaneChange,
                None => {}
            }
            if self.press_unmasked && new_type == Maneuver::Turn && atc != blinker {
                new_type = Maneuver::LaneChange;
            }
            lever_decided_turn = lever_type == Some(LeverChoice::Turn);
            if self.maneuver_type == Maneuver::LaneChange
                && new_type == Maneuver::Turn
                && (!matches!(
                    self.lane_change_state,
                    State::PreLaneChange | State::Starting
                ) || self.ev4_enabled
                    && self.lane_change_state == State::Starting
                    && matches!(self.atc_type.as_str(), "turn left" | "turn right")
                    && self.lane_change_ll_prob < 0.01
                    && (self.crossing.since >= 0.0 || self.lane_change_timer >= 2.0))
            {
                self.maneuver_type = Maneuver::Turn;
                self.lane_change_state = State::Off;
            } else if matches!(self.lane_change_state, State::Off | State::PreLaneChange) {
                self.maneuver_type = new_type;
            }
            if enabled && self.maneuver_type == Maneuver::Turn && self.enable_turn_desires {
                self.lane_change_state = State::Off;
                let side = if blinker == 1 { 1 } else { 2 };
                // Navigation's own turn: not the driver's lever, not the app.
                let atc_turn = atc_enabled
                    && !driver_enabled
                    && self.tesla.app_direction == 0
                    && matches!(self.atc_type.as_str(), "turn left" | "turn right");
                if !turn_allowed {
                    self.turn_near_open = false;
                } else if self.ev4_enabled || !atc_turn {
                    self.turn_near_open = true;
                } else if !self.turn_near_open {
                    // md: the recognizer's stop line decides when it is seen;
                    // TMAP's distance only without one.
                    let open = match self.stop_line_gate(&input.navigation, side) {
                        Some(open) => open || turn_map_passed(&input.navigation, side),
                        None => turn_near(&input.navigation, side, car.v_ego),
                    };
                    // A left turn crossed the centre line before the junction and
                    // an ATC right turn steered into a slip lane's traffic island
                    // (driver reports, 2026-12): while the NOO model still sees
                    // the yellow centre line on the left / a solid edge on the
                    // right the car is before the junction or beside the island.
                    // The blinker stays on; well past TMAP's point it goes anyway.
                    self.noo_turn_held = open
                        && input
                            .navigation
                            .noo_turn_lines
                            .is_some_and(|lines| match side {
                                1 => lines[0],
                                2 => lines[1],
                                _ => false,
                            })
                        && !turn_line_hold_passed(&input.navigation, side);
                    self.turn_near_open = open && !self.noo_turn_held;
                }
                if !turn_allowed {
                    self.turn_direction = 0;
                    self.lane_change_direction = 0;
                } else if !self.turn_near_open {
                    // Navigation's turn phase starts 43-70 m out; the model,
                    // given the turn desire there, turned at once and crossed
                    // the centre line (00000cf5 segment 54: 31 deg of wheel at
                    // 34 m, 20 m before a driver starts a left turn). Blinker
                    // now, the desire near the turn point.
                    self.turn_direction = 0;
                    self.lane_change_direction = 0;
                    self.turn_near_wait = side;
                } else {
                    self.turn_direction = side;
                    self.lane_change_direction = self.turn_direction;
                }
            } else {
                self.turn_direction = 0;
                match self.lane_change_state {
                    State::Off => {
                        if let Some(side) = side.filter(|side| {
                            let non_ev4_pre_lane_retry = non_ev4_freeway_pre_move
                                && atc_controlled
                                && !driver_enabled
                                && now - self.lane_change_busy_time >= 3.0
                                && now - self.atc_pre_lane_cancel_time >= 10.0
                                && crate::ev4::fresh_line(input)
                                && side.lane_change_available
                                && {
                                    let has_navi = car.can_valid
                                        && input.ev4.as_ref().is_some_and(|r| r.known());
                                    if has_navi {
                                        if blinker == 2 {
                                            matches!(
                                                side.lane_line_info_raw,
                                                10 | 15 | 20 | 25 | 35
                                            )
                                        } else {
                                            matches!(side.lane_line_info_raw, 10 | 15 | 20 | 25)
                                        }
                                    } else {
                                        matches!(side.lane_line_info_raw, 15 | 35)
                                    }
                                };
                            let new_request = !self.prev_desire_enabled
                                    || pocket_request
                                    || non_ev4_pre_lane_retry
                                    || (self.ev4.merge_active() && ev4_automatic)
                                    || (driver_enabled
                                        && (driver_changed || stalk_press == blinker))
                                    // An ATC request stays on while its change ended
                                    // unfinished (the driver cancelled it, a car came
                                    // alongside); carrot never re-armed it and the car
                                    // passed the turn (00000cf5 segment 79: one
                                    // cancel at 326 m, nothing to the turn).
                                    // To the left only with TMAP: the edge opening
                                    // before a junction reads as a pocket
                                    // (00000cf5 segment 54, from lane 1 of 4).
                                    || (!self.ev4_enabled && atc_only
                                        && left_guided
                                        && self.atc_retry_timer >= ATC_RETRY_S
                                        && self.atc_cancels < ATC_CANCELS_MAX);
                            enabled
                                && (if freeway_pre {
                                    self.ev4
                                        .prepare_requested(input, side, blinker, new_request)
                                } else {
                                    new_request
                                })
                                && (!below_speed || pocket || remote_low || pocket_request)
                        }) {
                            if freeway_pre {
                                self.ev4.preparing(input, blinker);
                            }
                            self.lane_change_state = State::PreLaneChange;
                            if !self.ev4_enabled {
                                self.lane_change_direction = blinker;
                            }
                            self.lane_change_ll_prob = 1.0;
                            self.lane_change_delay = self.config.delay_tenths * 0.1;
                            self.auto_lane_change_enable = last_lane(side) || stock_last_lane;
                            self.next_lane_change = false;
                        }
                    }
                    State::PreLaneChange => {
                        if let Some(side) = side {
                            self.lane_change_direction = blinker;
                            if self.next_lane_change && driver_enabled && stalk_press == blinker {
                                self.next_lane_change = false;
                            }
                            let torque = car.steering_pressed
                                && if blinker == 1 {
                                    car.steering_torque > 0.0
                                } else {
                                    car.steering_torque < 0.0
                                };
                            let bsd_active = side.bsd_hold_counter > 0 && self.config.bsd >= 0;
                            let clear = (side.lane_available || side.edge_available)
                                && !side.side_object_detected
                                && !bsd_active
                                && !side.rear.far_blocked()
                                && !side.rear.ttc_blocked();
                            let unverified = (self.ev4_enabled
                                || self.vetoed_pulse_frames > 0
                                || self.ev4.unverified_lamp != 0)
                                && driver_enabled
                                && self.ev4.unverified_lamp == blinker;
                            let in_tunnel = input.ev4.as_ref().is_some_and(|r| r.prohibited);
                            // A new lane can trigger ATC, but must pass the current LaneLineCheck policy.
                            let atc_geometry_release =
                                atc_only && auto_trigger && side.lane_change_available_geom;
                            let line_release = (ramp_ready
                                || ((atc_requested && driver_enabled && !unverified)
                                    || atc_geometry_release)
                                    && clear)
                                && !(city_atc_auto && !city_dashed_ok)
                                && !in_tunnel;
                            // A fresh opening can also admit a repeat after a confirmed crossing. Keep
                            // dashed confirmation separate and never count a remote command as an opening.
                            let atc_repeat_ready = atc_dashed_ready
                                || (right_atc_lane_change
                                    && !atc_pre_lane_move
                                    && !(city_atc_auto && !city_dashed_ok)
                                    && atc_geometry_release
                                    && atc_inputs_clear
                                    && self.carrot_lane_change_count == 0
                                    && !matches!(side.lane_line_info_mod, 0 | 5));
                            if atc_only
                                && (last_lane(side)
                                    || (stock_last_lane
                                        && !(self.next_lane_change
                                            && (side.lane_available_trigger
                                                || side.lane_appeared))))
                            {
                                self.auto_lane_change_enable = true;
                            }
                            if !enabled
                                || (below_speed && !pocket && !remote_low && !pocket_request)
                            {
                                self.lane_change_state = State::Off;
                                self.lane_change_direction = 0;
                            } else {
                                let solid = self.config.line_check >= 2
                                    && !side.lane_change_available_geom
                                    && (side.lane_available || side.edge_available);
                                let block_released = side.lane_change_available_released
                                    && (driver_enabled || self.auto_lane_change_enable)
                                    && !retry_blocked;
                                let gate = (side.lane_change_available_geom
                                    && (self.lane_change_delay == 0.0 || self.ev4.fast_triggered()))
                                    || side.lane_line_info_edge_detect
                                    || solid
                                    || block_released
                                    || line_release;
                                let start = pocket_request
                                    || if solid {
                                        line_release
                                            || (torque && !(bsd_active && self.config.bsd == 1))
                                    } else if bsd_active {
                                        torque && self.config.bsd != 1
                                    } else if side.rear.far_blocked() || side.rear.ttc_blocked() {
                                        torque
                                    } else if self.config.need_torque > 0
                                        || in_tunnel
                                        || (self.next_lane_change
                                            && !(atc_auto || atc_repeat_ready))
                                    {
                                        torque
                                    } else if unverified {
                                        torque && (side.lane_change_available || line_release)
                                    } else if driver_enabled || atc_auto {
                                        side.lane_change_available || line_release
                                    } else {
                                        (torque
                                            || auto_trigger
                                            || side.lane_line_info_edge_detect
                                            || block_released
                                            || atc_dashed_ready
                                            || ramp_ready)
                                            && (side.lane_change_available || line_release)
                                    };
                                // Only automatic Tesla requests wait for their own
                                // echoed, physically confirmed lamp session.
                                let signal_ready = !self.tesla.enabled
                                    || driver_enabled
                                    || (self.tesla.signal_request_id != 0
                                        && car.auto_turn_signal_ready_request_id
                                            == self.tesla.signal_request_id);
                                // ATC geometry or a matching blinker can otherwise bypass
                                // lane_change_available through line_release. Only gate entry.
                                let mut can_start = vehicle_ready
                                    && gate
                                    && !yellow[usize::from(blinker == 2)]
                                    && start
                                    && !lever_undecided
                                    && signal_ready
                                    && (!below_speed
                                        || pocket_start_allowed(car.v_ego, side, pocket_blindspot));
                                // NooLaneLineGuard: the NOO model sees a solid or yellow
                                // line on that side; the change waits for a dashed one.
                                self.noo_line_blocked = noo_line_guarded(
                                    self.config.noo_line_guard,
                                    driver_enabled,
                                    input.navigation.noo_line_block,
                                    blinker,
                                );
                                if self.noo_line_blocked {
                                    can_start = false;
                                }
                                if can_start && non_ev4_pre_lane_move && !driver_enabled && !torque {
                                    let oem_bsd = input
                                        .ev4
                                        .as_ref()
                                        .is_some_and(|r| r.oem_blind[usize::from(blinker == 2)]);
                                    let earlier = input.ev4.as_ref().is_some_and(|r| {
                                        r.earlier_exit(input.navigation.x_dist_to_turn, blinker)
                                    });
                                    let solid_hold_clear = !self.ev4_enabled
                                        || now >= self.ev4.solid_until(usize::from(blinker == 2));
                                    can_start = atc_dashed_ready
                                        && self.lane_change_delay == 0.0
                                        && !hold_route_lane
                                        && !earlier
                                        && !oem_bsd
                                        && solid_hold_clear;
                                }
                                if can_start && !self.ev4_enabled && atc_only && !torque {
                                    let oem_bsd = input
                                        .ev4
                                        .as_ref()
                                        .is_some_and(|r| r.oem_blind[usize::from(blinker == 2)]);
                                    can_start = !oem_bsd && !hold_route_lane;
                                    // Raw 0 also occurs on cars without OEM lane-type input.
                                    // Retain their geometry path.
                                    if right_atc_lane_change && side.lane_line_info_raw != 0 {
                                        can_start = can_start
                                            && if matches!(side.lane_line_info_mod, 0 | 5) {
                                                atc_dashed_ready
                                            } else {
                                                atc_inputs_clear
                                            };
                                    }
                                }
                                if can_start
                                    && self.ev4_enabled
                                    && (atc_only || ev4_automatic && !ev4.passing)
                                    && !torque
                                {
                                    let opening = atc_only
                                        && !ev4_automatic
                                        && self.auto_lane_change_enable
                                        && auto_trigger
                                        && line_release
                                        && side.edge_available
                                        && (side.lane_appeared || side.lane_available_trigger);
                                    let pure_atc = atc_only && !freeway_pre;
                                    let stable_required = freeway_pre
                                        || pure_atc
                                            && !ramp_ready
                                            && (blinker == 1
                                                || (side.lane_line_info_raw != 0
                                                    && matches!(side.lane_line_info_mod, 0 | 5)));
                                    let city = city_atc_auto && !ramp_ready;
                                    can_start = !hold_route_lane
                                        && (!stable_required || atc_auto)
                                        && (!city || city_dashed_ok)
                                        && self.ev4.atc_clear_for(
                                            input,
                                            side,
                                            blinker,
                                            opening,
                                            ramp_ready,
                                        );
                                }
                                if can_start && self.ev4_enabled && !torque {
                                    self.ev4.receding =
                                        driver_enabled && side.rear.receding && pocket_blindspot;
                                    can_start = !self.ev4.lane_risk(input, side, blinker);
                                }
                                if hold_route_lane && !torque {
                                    can_start = false;
                                }
                                let pending_city_signal = self.ev4.city.pending();
                                let guidance_side = match self.atc_type.as_str() {
                                    "atc left" | "turn left prepare" => 1,
                                    "atc right" | "turn right prepare" => 2,
                                    _ => 0,
                                };
                                let explicit_remote =
                                    driver_enabled && self.bluetooth_lane_signal == blinker;
                                if !physical_driver
                                    && !explicit_remote
                                    && !(torque && !pending_city_signal)
                                    && (pending_city_signal
                                        || (guidance_side != 0
                                            && guidance_side == self.ev4.city.blocked_direction())
                                        || (city_side != 0
                                            && assistant_direction.is_none()
                                            && self.carrot_lane_change_count == 0))
                                {
                                    let city_automatic =
                                        atc_only || (city_direction != 0 && city_pre_lane_move && can_start);
                                    let native_ev4 = self.ev4_enabled && !self.kick_supported;
                                    let front_clear =
                                        target_front_clear(input, usize::from(blinker == 2));
                                    let radar_valid =
                                        input.ev4.as_ref().is_some_and(|r| r.radar_valid);
                                    city_checked = city_side == blinker
                                        && city_automatic
                                        && input.indicator.navigation_valid
                                        && input.indicator.valid
                                        && input.indicator.assistant_valid
                                        && !below_speed
                                        && self.config.need_torque == 0
                                        && !driver_enabled
                                        && physical_stalk_press == 0
                                        && assistant_direction.is_none()
                                        && self.carrot_lane_change_count == 0
                                        && (!self.next_lane_change || self.atc_repeat_crossed)
                                        && radar_valid
                                        && self.ev4.city.candidate(
                                            input,
                                            side,
                                            blinker,
                                            front_clear,
                                            atc_only,
                                            native_ev4,
                                        );
                                    let ready = city_checked
                                        && self.ev4.city.ready(
                                            input,
                                            blinker,
                                            self.boundary_indicator.blocked,
                                            native_ev4,
                                        );
                                    if self.ev4.city.pending() {
                                        self.boundary_indicator.own(now, blinker);
                                        self.own_lamp_solo = false;
                                    }
                                    can_start &= ready
                                        && front_clear
                                        && side.lane_available
                                        && !side.side_object_detected;
                                    if can_start {
                                        self.ev4.city.clear(false);
                                    }
                                }
                                if can_start
                                    && assistant_direction.is_some()
                                    && !self.tesla.enabled
                                    && self.assistant.signal_route() != "ordinary"
                                {
                                    // Reserve our lamp before publishing its intent: a
                                    // delayed blink must never become driver input.
                                    self.boundary_indicator.own(now, blinker);
                                    self.own_lamp_solo = false;
                                    let d = assistant_direction.as_deref().unwrap_or_default();
                                    can_start = self.assistant.request_signal(now, d, car);
                                } else if !self.assistant.signal_id().is_empty() {
                                    // Once armed, losing admission cancels the attempt.
                                    can_start = false;
                                    self.assistant.publish(
                                        now,
                                        "rejected",
                                        "lane_conditions_changed",
                                    );
                                    self.carrot_lane_change_count = 0;
                                    self.lane_change_state = State::Off;
                                    self.lane_change_direction = 0;
                                }
                                if can_start {
                                    if city_direction != 0 && city_pre_lane_move {
                                        if let Some(r) =
                                            input.ev4.as_ref().filter(|r| car.can_valid && r.known())
                                        {
                                            let lane = i16::from(r.lane);
                                            self.ev4.city_pre_lane_start = if city_direction == 1 {
                                                -lane
                                            } else {
                                                lane
                                            };
                                        }
                                    }
                                    self.ev4.watch = self.ev4_enabled
                                        && !torque
                                        && crate::ev4::Policy::inside_lane(input);
                                    if ev4_automatic {
                                        self.ev4.admitted(ev4, input);
                                    }
                                    if !driver_enabled
                                        && self.config.ev4.kick_model
                                        && !car.left_blinker
                                        && !car.right_blinker
                                    {
                                        self.boundary_indicator.own(now, blinker);
                                        self.own_lamp_solo = false;
                                    }
                                    self.lane_change_state = State::Starting;
                                    if pocket_request {
                                        self.pocket_done = true;
                                    }
                                }
                            }
                        } else {
                            self.lane_change_state = State::Off;
                            self.lane_change_direction = 0;
                        }
                    }
                    State::Starting => {
                        // A press before the centre crossed the line re-lights this
                        // change's lamp and is ignored, never a second request.
                        let since = self
                            .crossing
                            .update(&input.model.lane_lines, self.lane_change_direction == 1);
                        // A car in the target side's blind spot before the car's
                        // centre crossed the line: wait again instead of going on
                        // (00000cf5 segment 79: the right BSD lit 0.25 s into an
                        // ATC change and the driver had to steer it back).
                        let target_bsd = if self.lane_change_direction == 1 {
                            car.left_blindspot
                        } else {
                            car.right_blindspot
                        };
                        // The driver pushing towards the change overrides it, as the
                        // driver's push overrides BSD at the start.
                        let pushing = car.steering_pressed
                            && if self.lane_change_direction == 1 {
                                car.steering_torque > 0.0
                            } else {
                                car.steering_torque < 0.0
                            };
                        let receding_rear = self.ev4_enabled
                            && if self.lane_change_direction == 1 {
                                self.left.rear.receding
                            } else {
                                self.right.rear.receding
                            };
                        if target_bsd
                            && !receding_rear
                            && since < 0.0
                            && self.config.bsd >= 0
                            && !pushing
                        {
                            self.lane_change_state = State::PreLaneChange;
                            self.lane_change_ll_prob = 1.0;
                        }
                        if stalk_press != 0 && since >= 0.0 {
                            self.queued_lane_change = stalk_press;
                        }
                        self.lane_change_ll_prob =
                            maximum(self.lane_change_ll_prob - 2.0 * DT, 0.0);
                        // In the next lane for LANE_SETTLED_S: one change is done,
                        // whatever the model's probability says. A further lane is
                        // a new request with its own checks (ATC asks again).
                        let settled = self
                            .settled
                            .update(&input.model.lane_lines, &input.model.lane_line_probs)
                            .is_some_and(|s| s >= LANE_SETTLED_S);
                        if (input.lane_change_prob < 0.02 && self.lane_change_ll_prob < 0.01)
                            || (settled && !self.ev4_enabled)
                        {
                            self.lane_change_state = State::Finishing;
                            self.finishing_timer = 0.0;
                            if self.atc_type.starts_with("merge") {
                                self.merge_done = true;
                            }
                        }
                    }
                    State::Finishing => {
                        self.finishing_timer += DT;
                        if stalk_press != 0
                            && (self.crossing.since >= 0.0
                                || self.finishing_timer >= STALK_QUEUE_GUARD_S)
                        {
                            self.queued_lane_change = stalk_press;
                        }
                        self.lane_change_ll_prob = minimum(self.lane_change_ll_prob + DT, 1.0);
                        if self.lane_change_ll_prob > 0.99 {
                            self.display_position.completed(self.lane_change_direction);
                            if self.ev4_enabled {
                                self.ev4
                                    .crossed_lane(self.lane_change_direction, &self.config.ev4);
                            } else {
                                self.ev4.completed_lane_non_ev4(self.lane_change_direction);
                            }
                            self.lane_change_direction = 0;
                            if enabled {
                                self.lane_change_state = State::PreLaneChange;
                                if !self.ev4_enabled {
                                    self.lane_change_direction = blinker;
                                }
                                self.next_lane_change =
                                    !(driver_enabled && self.queued_lane_change == blinker);
                                self.atc_repeat_crossed = self.crossing.since >= 0.0;
                                if right_atc_lane_change {
                                    // Re-arm only at the new last lane. The previous opening may still be visible.
                                    self.auto_lane_change_enable = false;
                                }
                                self.queued_wait = 0.0;
                            } else {
                                self.lane_change_state = State::Off;
                            }
                        }
                    }
                }
            }
        }
        if matches!(self.lane_change_state, State::Off | State::PreLaneChange) {
            self.lane_change_timer = 0.0;
        } else {
            self.lane_change_timer += DT;
        }
        self.atc_retry_timer = if self.lane_change_state == State::Off && atc_only {
            self.atc_retry_timer + DT
        } else {
            0.0
        };
        self.left.commit_last();
        self.right.commit_last();
        self.prev_desire_enabled = enabled;
        // A retained direction must still cancel on opposing torque even after
        // the live blinker or ATC cue drops. Python checks both sources
        // independently (desire_helper.py).
        let indicates = |d| blinker == d || self.lane_change_direction == d;
        let against = car.steering_pressed
            && ((car.steering_torque < 0.0 && indicates(1))
                || (car.steering_torque > 0.0 && indicates(2)));
        if !city_checked && self.ev4.city.pending() {
            self.ev4.city.clear(true);
            self.auto_turn_signal = 0;
            if self.lane_change_state == State::PreLaneChange && !physical_driver {
                self.lane_change_state = State::Off;
                self.lane_change_direction = 0;
            }
        }
        if self.lane_change_state != State::Off {
            self.lane_change_busy_time = now;
            if self.ev4_enabled {
                self.ev4.note_busy(now);
            }
        }
        let cancelled_maneuver = against && self.lane_change_state != State::Off;
        if cancelled_maneuver {
            if self.carrot_lane_change_count > 0 && self.carrot_blinker_state != 0 {
                self.vetoed_pulse_side = self.carrot_blinker_state;
                self.vetoed_pulse_frames = self.carrot_lane_change_count;
                self.carrot_lane_change_count = 0;
            }
            self.lane_change_direction = 0;
            self.lane_change_state = State::Off;
            self.blinker_ignore = true;
            self.atc_dashed_count = 0;
            self.atc_repeat_crossed = false;
            self.next_lane_change = false;
            if atc_only {
                self.atc_cancels = self.atc_cancels.saturating_add(1);
            }
        }
        if (cancelled_maneuver || cancel_atc_change) && atc_pre_lane_move {
            self.atc_pre_lane_cancel_time = now;
        }
        if matches!(self.lane_change_state, State::Off | State::PreLaneChange) {
            self.crossing = LaneCrossing::default();
            self.settled = LaneSettled::default();
        }
        if self.lane_change_state == State::PreLaneChange && self.queued_lane_change != 0 {
            self.queued_wait += DT;
        }
        if self.lane_change_state == State::Off
            || (self.lane_change_state == State::Starting && previous_state == State::PreLaneChange)
            || (self.lane_change_state == State::PreLaneChange
                && (self.queued_wait >= LEVER_REQUEST_WAIT_S || self.queued_lane_change != blinker))
        {
            self.queued_lane_change = 0;
        }
        if self.double_tap_side != 0 {
            let changing = matches!(self.lane_change_state, State::Starting | State::Finishing);
            let since_press = self
                .last_press_frame
                .map_or(f64::INFINITY, |prev| self.frame.saturating_sub(prev) as f64 * DT);
            if (self.lane_change_state == State::Off && since_press > 1.0)
                || (blinker != 0 && blinker != self.double_tap_side)
            {
                self.double_tap_side = 0;
            } else if changing && previous_state != State::PreLaneChange {
                self.queued_lane_change = self.double_tap_side;
                self.double_tap_side = 0;
                self.queued_from_double = true;
            }
        }
        self.queued_from_double = self.queued_from_double && self.queued_lane_change != 0;
        self.lane_change_double = self.double_tap_side != 0 || self.queued_from_double;
        let hold = self.lever_wait.update_hold(self.lane_change_state, blinker);
        self.blinker_hold_direction = if self.queued_lane_change != 0 {
            self.queued_lane_change
        } else {
            hold
        };
        // A navigation dropout may keep a turn, but a cancellation or a
        // new lane change must never revive the previous turn direction.
        if !self.ev4_enabled && turn_allowed && self.lane_change_state == State::Off {
            self.hold_turn(input, driver);
        } else {
            self.clear_turn_hold();
        }
        // The EV4 Python helper retains the last turn direction while idle.
        // A direction alone is neither a request nor an active maneuver.
        if !self.ev4_enabled && self.lane_change_state == State::Off && self.turn_direction == 0 {
            self.lane_change_direction = 0;
        }
        self.lever_turn = lever_decided_turn && self.turn_direction != 0;
        self.desire = if self.turn_direction != 0 {
            self.lane_change_direction = self.turn_direction;
            self.turn_direction
        } else if matches!(self.lane_change_state, State::Starting | State::Finishing)
            && self.lane_change_direction != 0
        {
            self.lane_change_direction + 2
        } else {
            0
        };
        self.turn_pulse.update(
            self.desire,
            &input.model.desire_state,
            input
                .model
                .orientation_rate_z
                .first()
                .copied()
                .unwrap_or(0.0),
        );
        if self.tesla.enabled {
            self.tesla_auto_signal(input, atc_enabled, atc, driver, previous_state);
            if self.lane_change_state == State::Off || self.tesla.lane_completed {
                self.tesla.app_direction = 0;
            }
        }
        // Missing feedback is not completion; the caller reports unknown.
        let phase = match self.lane_change_state {
            State::Off => "off",
            State::PreLaneChange => "preLaneChange",
            State::Starting => "laneChangeStarting",
            State::Finishing => "laneChangeFinishing",
        };
        let direction = match self.lane_change_direction {
            1 => "left",
            2 => "right",
            _ => "none",
        };
        let crossed = self.crossing.since >= 0.;
        self.assistant.after(now, phase, direction, crossed);
        if matches!(self.lane_change_state, State::Off | State::Starting) {
            self.keep_pulse_timer = 0.0;
        } else if self.lane_change_state == State::PreLaneChange {
            self.keep_pulse_timer += DT;
            if self.keep_pulse_timer > 1.0 {
                self.keep_pulse_timer = 0.0;
            } else if matches!(self.desire, 5 | 6) {
                self.desire = 0;
            }
        }
        // Origin is latched before injected lamps can look like driver input.
        // preLaneChange is excluded: indicate only actual lane changes.
        let changing = matches!(self.lane_change_state, State::Starting | State::Finishing);
        // Record the initiator once: a matching route or releasing the driver's
        // lever during a manual change must not make it an ATC announcement
        // (carrot 1aebc9dc4).
        if !changing {
            self.atc_lane_change = false;
            self.auto_overtake_direction = 0;
            self.keep_right_lane_change = false;
        } else if !matches!(previous_state, State::Starting | State::Finishing) {
            self.auto_overtake_direction = 0;
            self.keep_right_lane_change = false;
            if !driver_enabled
                && physical_stalk_press == 0
                && remote.is_none()
                && self.tesla.app_direction == 0
            {
                if self.ev4.pass_direction() == 1 && self.lane_change_direction == 1 {
                    self.auto_overtake_direction = 1;
                } else if self.ev4.pass_direction() == 2 && self.lane_change_direction == 2 {
                    self.auto_overtake_direction = 2;
                } else if self.ev4.keep_right_active() && self.lane_change_direction == 2 {
                    self.keep_right_lane_change = true;
                }
            }
            self.atc_lane_change = assistant_direction.is_none()
                && self.tesla.app_direction == 0
                && self.carrot_lane_change_count == 0
                && ((atc_enabled && !driver_enabled && (atc_only || atc_pre_lane_move))
                    || (self.tbt_lane_input && driver_enabled && physical_stalk_press == 0));
        }
        // An ATC turn whose desire waits for the turn point keeps its lamp on
        // from the turn cue: lamps that follow the desire (CAN-FD SPAS) stayed
        // dark until 9-18 m before the junction (00000d17 segments 3-5).
        let desire_turning = matches!(self.desire, 1 | 2);
        let turning = desire_turning || self.turn_near_wait != 0;
        let turn_side = if desire_turning {
            self.lane_change_direction
        } else {
            self.turn_near_wait
        };
        let city_waiting =
            self.ev4.city.request_ns() != 0 && self.lane_change_state == State::PreLaneChange;
        let (continuing, signal_side) = if self.auto_turn_signal_lane_change {
            (changing || city_waiting, self.lane_change_direction)
        } else {
            (turning, turn_side)
        };
        if !continuing || signal_side != self.auto_turn_signal {
            self.auto_turn_signal = 0;
        }
        if self.auto_turn_signal == 0
            && self.remote_lane
            && !driver_enabled
            && !self.tesla.enabled
            && self.lane_change_state == State::Starting
            && previous_state == State::PreLaneChange
        {
            // A remote lane change lights its lamp like an ATC one; carrot
            // left it dark on every lamp-output car but Tesla.
            self.auto_turn_signal = self.lane_change_direction;
            self.auto_turn_signal_lane_change = true;
        }
        if self.lane_change_state == State::Off && self.carrot_lane_change_count == 0 {
            self.remote_lane = false;
        }
        if self.auto_turn_signal == 0 && atc_enabled && !driver_enabled && self.atc_active == 1 {
            if turning && matches!(self.atc_type.as_str(), "turn left" | "turn right") {
                self.auto_turn_signal = turn_side;
                self.auto_turn_signal_lane_change = false;
            } else if city_waiting
                || (self.lane_change_state == State::Starting
                    && (atc_only
                        || city_side != 0
                        || city_direction != 0
                        || non_ev4_freeway_pre_move))
            {
                self.auto_turn_signal = self.lane_change_direction;
                self.auto_turn_signal_lane_change = true;
            }
        }
        {
            let allowed = self.config.ev4.kick_model
                && !changing
                && self.desire_disable_count == 0
                && !driver_enabled
                && !self.blinker_ignore
                && self.atc_active != 2;
            let fork_veto = if self.ev4_enabled {
                self.ev4.fork_cancel.veto()
            } else {
                0
            };
            let (lamp, completed) = self.ev4_lamp.update(
                input,
                &self.atc_type,
                self.boundary_indicator.blocked,
                self.turn_disable_count != 0,
                allowed,
                fork_veto,
            );
            if lamp != 0 {
                self.boundary_indicator.own(now, lamp);
                self.own_lamp_solo = false;
                self.auto_turn_signal = lamp;
                self.auto_turn_signal_lane_change = false;
            } else if self.config.ev4.kick_model
                && !self.auto_turn_signal_lane_change
                && self.auto_turn_signal == completed
            {
                self.auto_turn_signal = 0;
            }
        }
        if self.ev4_enabled {
            if cancelled_maneuver || cancel_atc_change {
                self.ev4
                    .fork_cancel
                    .oppose(input, self.driver_blinker_state);
                self.ev4.driver_cancel(now, freeway_pre);
            }
        } else if cancelled_maneuver || cancel_atc_change {
            self.ev4.cancel_by_countersteer(&self.config.ev4);
        }
        if matches!(previous_state, State::Starting | State::Finishing)
            && matches!(self.lane_change_state, State::Off | State::PreLaneChange)
        {
            self.ev4.finished(
                previous_state == State::Finishing && self.lane_change_ll_prob > 0.99,
                previously_crossed,
                input,
                &self.config.ev4,
            );
        }
        self.city_lane_signal_request_ns = self.ev4.city.request_ns();
        Ok(self.desire)
    }
}

/// Turn hold: once a turn desire has the car turning (TURN_HOLD_START_DEG by the
/// model's own yaw rate), the desire stays until the turn is done (turn_done),
/// for at most TURN_HOLD_MAX_S after it would have ended:
/// navigation's turn state flickering to none near the junction, or the 80 deg
/// rule, no longer drop it mid-turn. The driver steering against it, the other
/// blinker or lateral control off releases it at once.
const TURN_HOLD_START_DEG: f64 = 5.0;
const TURN_HOLD_DONE_DEG: f64 = 60.0;
const TURN_HOLD_MAX_S: f64 = 8.0;
/// Past TURN_HOLD_DONE_DEG the turn is done once the model's planned yaw rate a
/// second ahead (orientation_rate_z[10], 0.98 s) falls below TURN_EASED_RATIO of
/// now or TURN_EASED_DPS: the exit road straight ahead. Ending at 60 deg flat cut
/// most turns short (field 12-07, 8 turns with the desire: 6 ended at 57-64 deg
/// of 67-112; Tucson 00000473 segment 128, a 112 deg right turn: the model went
/// straight once it ended at 64 deg and the driver steered the rest).
const TURN_EASED_RATIO: f64 = 0.4;
const TURN_EASED_DPS: f64 = 5.0;
/// No turn is held past this.
const TURN_HOLD_MAX_DEG: f64 = 150.0;

impl DesireHelper {
    fn turn_done(&self, input: &Input) -> bool {
        let rate = |i: usize| {
            input
                .model
                .orientation_rate_z
                .get(i)
                .copied()
                .unwrap_or(0.0)
                .abs()
                .to_degrees()
        };
        let eased = rate(10) < (TURN_EASED_RATIO * rate(0)).max(TURN_EASED_DPS);
        self.turn_hold_heading >= TURN_HOLD_MAX_DEG
            || (self.turn_hold_heading >= TURN_HOLD_DONE_DEG && eased)
    }

    fn hold_turn(&mut self, input: &Input, driver: u8) {
        let car = &input.car;
        let rate = input
            .model
            .orientation_rate_z
            .first()
            .copied()
            .unwrap_or(0.0)
            .abs()
            .to_degrees();
        if self.turn_direction != 0 {
            if self.turn_hold_side != self.turn_direction {
                self.turn_hold_side = self.turn_direction;
                self.turn_hold_heading = 0.0;
            }
            self.turn_hold_heading += rate * DT;
            self.turn_hold_time = 0.0;
            return;
        }
        let side = self.turn_hold_side;
        if side == 0 {
            return;
        }
        let against = car.steering_pressed
            && ((car.steering_torque < 0.0 && side == 1)
                || (car.steering_torque > 0.0 && side == 2));
        let keep = self.turn_hold_heading >= TURN_HOLD_START_DEG
            && !self.turn_done(input)
            && self.turn_hold_time < TURN_HOLD_MAX_S
            && input.lateral_active
            && !against
            && !(driver != 0 && driver != side);
        if keep {
            self.turn_direction = side;
            self.lane_change_direction = side;
            self.turn_hold_heading += rate * DT;
            self.turn_hold_time += DT;
        } else {
            self.clear_turn_hold();
        }
    }

    fn clear_turn_hold(&mut self) {
        self.turn_hold_side = 0;
        self.turn_hold_heading = 0.0;
        self.turn_hold_time = 0.0;
    }
}

/// Below `MIN_SPEED` a waiting turn-pocket request starts only at walking pace
/// or faster, into a lane the model sees (`lane_change_available`), with the
/// blind spot and side clear. The car's own blind-spot signal counts even when
/// Metres from the turn point below which the turn phase no longer looks for a pocket.
const POCKET_TURN_MIN_DIST: f64 = 30.0;
/// Seconds in the next lane after which a change ends even if the model's
/// lane-change probability stays up (phone models: normal changes finished a
/// median 1.3 s, 90 % 2.1 s after the crossing; the second lane came 2.2-4.5 s).
const LANE_SETTLED_S: f64 = 1.5;
/// In the turn phase with no lane beside the car the turn desire starts below
/// this speed and this close to the turn point. A lane or a bus bay beside the
/// car leaves more than CURB_LANE_EDGE_M to the edge (00000cf5 segment 70: 1.4 m
/// and more in lane 4 of 5; the curb lanes of segments 74, 114, 186: 0.5-1.1 m).
const CURB_TURN_MAX_KPH: f64 = 40.0;
const CURB_TURN_MAX_DIST: f64 = 20.0;
const CURB_LANE_EDGE_M: f64 = 1.2;
/// An ATC request whose lane change ended unfinished waits again after this long.
const ATC_RETRY_S: f64 = 3.0;
/// After this many driver cancels the ATC request is left to the driver.
const ATC_CANCELS_MAX: u8 = 2;

/// `LaneChangeBsd` tells the side state to ignore it.
/// NooLaneLineGuard: whether a lane change toward `blinker` (1 left, 2 right)
/// waits on the NOO aux head's solid or yellow line. 1 holds automatic
/// changes only, 2 the driver's too.
pub fn noo_line_guarded(guard: i32, driver: bool, block: [bool; 2], blinker: u8) -> bool {
    let side = match blinker {
        1 => block[0],
        2 => block[1],
        _ => false,
    };
    side && (guard >= 2 || (guard == 1 && !driver))
}

/// Minimum front gap and 3 s closing projection for ATC lane-change admission
/// (matches `desire_lib/atc_gap.py`).
const ATC_FRONT_GAP_MIN_M: f64 = 5.0;
const ATC_FRONT_PREDICT_SEC: f64 = 3.0;

fn target_front_clear(input: &Input, side: usize) -> bool {
    let v_ego = input.car.v_ego;
    let lead_clear = |lead: &crate::types::Lead| {
        if !lead.status {
            return true;
        }
        if !lead.d_rel.is_finite() {
            return false;
        }
        if lead.d_rel < 0.0 {
            return true;
        }
        let v_rel = lead.v_relative(v_ego);
        v_rel.is_finite()
            && lead.d_rel >= ATC_FRONT_GAP_MIN_M
            && lead.d_rel + v_rel * ATC_FRONT_PREDICT_SEC >= ATC_FRONT_GAP_MIN_M
    };
    let ev4_tracks_clear = input.ev4.as_ref().is_none_or(|r| {
        r.radar_valid
            && r.tracks[side].iter().filter(|t| !t.cut_in).all(|t| {
                t.distance.is_finite()
                    && (t.distance < 0.0
                        || (t.relative.is_finite()
                            && t.distance >= ATC_FRONT_GAP_MIN_M
                            && t.distance + t.relative * ATC_FRONT_PREDICT_SEC
                                >= ATC_FRONT_GAP_MIN_M))
            })
    });
    ev4_tracks_clear
        && lead_clear(&input.leads[side])
        && input.objects[side].iter().all(lead_clear)
}

fn pocket_start_allowed(v_ego: f64, side: &SideState, blindspot: bool) -> bool {
    v_ego >= POCKET_MIN_SPEED
        && side.lane_change_available
        && side.bsd_hold_counter == 0
        && !side.side_object_detected
        && !blindspot
}

/// Distance to the turn within which an ATC lane request with no lane on its
/// side yet blinks and waits for the turn pocket. Farther out it waits without
/// the lamp and starts once the pocket is seen; 60 m keeps the lamp on through
/// the legal 30 m before the turn with room to spare. At 100 m the Hanam
/// queue still blinked toward the curb for 28 s (00000d0c 116 min, 90 m).
const LAST_LANE_WAIT_M: f64 = 60.0;

/// No lane to change into on this side now: the last lane, or less than a
/// lane's width (2.5 m, held over frames) to the road edge.
fn no_lane_yet(side: &SideState) -> bool {
    last_lane(side) || (!side.lane_available && !side.edge_available)
}

fn last_lane(side: &SideState) -> bool {
    side.lane_exist_count.counter <= 0 && !side.lane_change_available_geom
}

/// A driver begins a left turn about 11 m before TMAP's turn point and a right
/// turn about 6 m after it (30 turns, 10 drives). The navigation turn desire
/// starts within these distances of TMAP's point (or `TURN_NEAR_S` of travel,
/// if longer), so TMAP's ±10 m still gives the desire before the driver's
/// onset, and never 40-70 m early. The blinker is not delayed.
///
/// Right turns get more lead (00000d17 segment 4: the desire at 9 m and 22 km/h,
/// the wheel only at -60 deg 7 m past the point, the driver took over).
const TURN_LEFT_NEAR_M: f64 = 20.0;
const TURN_RIGHT_NEAR_M: f64 = 16.0;
const TURN_NEAR_S: f64 = 1.2;
const TURN_RIGHT_NEAR_S: f64 = 2.2;

/// md: the Carrot recognizer's stop line marks where the junction begins far
/// better than TMAP's ±10 m. A left turn's desire waits until the car is at the
/// line, a right turn's until it is close; a line last seen near that then went
/// under the bonnet counts as reached. A line out of step with TMAP's turn point
/// (another junction's) is not used, and one lost from far away (a car ahead
/// hides it) hands back to the TMAP distance.
const STOP_OPEN_LEFT_M: f64 = 4.0;
const STOP_OPEN_RIGHT_M: f64 = 12.0;
const STOP_PASSED_M: f64 = 9.0;
const STOP_PASSED_S: f64 = 0.3;
const STOP_LOST_S: f64 = 1.0;
/// TMAP's turn point minus the stop line distance, metres, for a line of this junction.
const STOP_MATCH_M: (f64, f64) = (-15.0, 30.0);

impl DesireHelper {
    /// `Some(open)` while the stop line decides, `None` for the TMAP distance.
    fn stop_line_gate(&mut self, nav: &crate::types::Navigation, side: u8) -> Option<bool> {
        let matched = nav.stop_line_m.filter(|d| {
            d.is_finite() && (STOP_MATCH_M.0..=STOP_MATCH_M.1).contains(&(nav.x_dist_to_turn - d))
        });
        if let Some(distance) = matched {
            self.turn_stop_seen = Some(distance);
            self.turn_stop_lost = 0.0;
            let open = if side == 1 {
                STOP_OPEN_LEFT_M
            } else {
                STOP_OPEN_RIGHT_M
            };
            return Some(distance <= open);
        }
        let last = self.turn_stop_seen?;
        self.turn_stop_lost += DT;
        if last <= STOP_PASSED_M {
            Some(self.turn_stop_lost >= STOP_PASSED_S)
        } else if self.turn_stop_lost <= STOP_LOST_S {
            Some(false)
        } else {
            self.turn_stop_seen = None;
            None
        }
    }
}

/// TMAP says the car is at or past where a driver begins the turn: a stop line
/// still read as ahead is wrong, the desire goes.
fn turn_map_passed(nav: &crate::types::Navigation, side: u8) -> bool {
    nav.x_turn_info == i32::from(side) && nav.x_dist_to_turn <= if side == 1 { 0.0 } else { -6.0 }
}

/// Past TMAP's turn point far enough that a line still seen no longer holds the
/// turn: at the point for a left turn, 20 m on for a right turn (a slip lane
/// passes beside the point with the island's edge still on its right).
fn turn_line_hold_passed(nav: &crate::types::Navigation, side: u8) -> bool {
    nav.x_turn_info == i32::from(side)
        && nav.x_dist_to_turn
            <= if side == 1 {
                0.0
            } else {
                TURN_RIGHT_LINE_PASSED_M
            }
}

const TURN_RIGHT_LINE_PASSED_M: f64 = -20.0;

fn turn_near(nav: &crate::types::Navigation, side: u8, v_ego: f64) -> bool {
    let distance = nav.x_dist_to_turn;
    let (base, seconds) = if side == 1 {
        (TURN_LEFT_NEAR_M, TURN_NEAR_S)
    } else {
        (TURN_RIGHT_NEAR_M, TURN_RIGHT_NEAR_S)
    };
    // No usable distance for this side's turn: do not hold the turn back.
    nav.x_turn_info != i32::from(side)
        || !distance.is_finite()
        || distance <= base.max(v_ego.max(0.0) * seconds)
}

fn classify(
    input: &Input,
    side: &SideState,
    turn_desire: bool,
    atc: &str,
    old: Maneuver,
    ev4: bool,
) -> Maneuver {
    let speed = input.car.v_ego * 3.6;
    let mut score = i32::from(speed < 30.0 || (speed < 40.0 && input.car.a_ego < -1.0));
    score += i32::from(speed < 40.0 && !side.lane_available && !side.edge_available);
    score += i32::from(speed < 40.0 && side.lane_exist_count.counter < 10);
    score += i32::from(turn_desire);
    if matches!(atc, "turn left" | "turn right") {
        score += 2;
    } else if matches!(atc, "fork left" | "fork right" | "atc left" | "atc right")
        || (!ev4 && matches!(atc, "merge left" | "merge right"))
    {
        score -= 2;
    }
    if score >= 2 {
        if ev4 {
            let imminent = matches!(atc, "turn left" | "turn right")
                && (0.0..=20.0).contains(&input.navigation.x_dist_to_turn)
                && speed < 35.0
                && !side.lane_available;
            return if side.dist_to_edge_far > 4.0 || imminent {
                Maneuver::Turn
            } else {
                old
            };
        }
        // carrot required the road edge on that side to be over 4 m away at
        // every speed. At an intersection the model's edge sits on the centre
        // line (~2-4 m), so a blinker below the lane-change speed - where it can
        // only mean a turn - waited 1.5-3 s for the edge to recede while the
        // model kept following the lane (route 00000cb1: 7 of 9 turns, the
        // driver steering each). Below MIN_SPEED the edge no longer gates it.
        // Navigation's turn phase with no lane beside the car (already in the
        // curb lane): there is no lane change to wait for, so the near edge does
        // not hold the turn back either (00000cf5 segment 114: 0.7 m from the
        // curb, waiting for a right lane change until 4 m past the turn point).
        let curb_lane_turn = matches!(atc, "turn left" | "turn right")
            && !side.lane_available
            && !side.edge_available
            && side.dist_to_edge < CURB_LANE_EDGE_M
            && side.bsd_hold_counter == 0
            && input.navigation.x_dist_to_turn < CURB_TURN_MAX_DIST
            && speed < CURB_TURN_MAX_KPH;
        if side.dist_to_edge_far > 4.0 || speed < crate::types::MIN_SPEED * 3.6 || curb_lane_turn {
            Maneuver::Turn
        } else {
            old
        }
    } else {
        Maneuver::LaneChange
    }
}

#[cfg(test)]
mod atc_last_lane_tests {
    use super::DesireHelper;
    use crate::types::Navigation;

    fn blink(kind: &str, right_last: bool, distance: f64) -> u8 {
        let mut helper = DesireHelper::new(false, None);
        // last_lane: no outer line for a while and no room to the edge
        helper.right.lane_exist_count.counter = if right_last { -5 } else { 5 };
        helper.right.lane_available = !right_last;
        helper.right.lane_change_available_geom = !right_last;
        let navigation = Navigation {
            atc_type: kind.into(),
            x_dist_to_turn: distance,
            ..Navigation::default()
        };
        helper
            .atc_blinker(&navigation, 0, None, Default::default(), 0)
            .0
    }

    #[test]
    fn no_early_pre_turn_lane_change_blink_toward_the_curb() {
        assert_eq!(blink("atc right", true, 190.), 0);
        assert_eq!(blink("atc right", true, 90.), 0);
        assert_eq!(blink("atc right", false, 190.), 2);
    }

    #[test]
    fn a_curb_line_read_as_a_lane_line_is_not_a_lane() {
        let mut helper = DesireHelper::new(false, None);
        helper.right.lane_exist_count.counter = 5; // an outer "line" is seen
        helper.right.lane_available = false; // but 1 m to the road edge
        helper.right.edge_available = false;
        let navigation = Navigation {
            atc_type: "atc right".into(),
            x_dist_to_turn: 190.,
            ..Navigation::default()
        };
        assert_eq!(
            helper
                .atc_blinker(&navigation, 0, None, Default::default(), 0)
                .0,
            0
        );
    }

    #[test]
    fn near_the_turn_the_last_lane_blinks_and_waits_for_the_pocket() {
        assert_eq!(blink("atc right", true, 45.), 2);
        assert_eq!(blink("atc left", false, 45.), 1);
    }

    #[test]
    fn the_turn_and_forks_still_blink_from_the_last_lane() {
        assert_eq!(blink("turn right", true, 190.), 2);
        assert_eq!(blink("fork right", true, 190.), 2);
    }
}

#[cfg(test)]
mod lane_command_tests {
    use super::DesireHelper;
    use crate::types::Navigation;

    #[test]
    fn only_left_or_right_lane_change_commands_request_a_side() {
        for (argument, expected) in [
            ("LEFT", 1),
            ("RIGHT", 2),
            ("", 0),
            ("CANCEL", 0),
            ("left", 0),
        ] {
            let mut helper = DesireHelper::new(false, None);
            let navigation = Navigation {
                command_index: 7,
                command: "LANECHANGE".into(),
                argument: argument.into(),
                ..Navigation::default()
            };
            let (blinker, _) = helper.atc_blinker(&navigation, 0, None, Default::default(), 0);
            assert_eq!(blinker, expected, "{argument:?}");
            assert_eq!(helper.carrot_cmd_index_last, 7, "{argument:?} is consumed");
        }
    }
}

#[cfg(test)]
mod classify_tests {
    use super::{classify, Maneuver};
    use crate::{side::SideState, types::Input};

    #[test]
    fn ev4_near_edge_turn_requires_an_imminent_navigation_turn_without_an_outer_lane() {
        let mut side = SideState::new("right");
        side.dist_to_edge_far = 2.5;
        let mut input = Input::default();
        input.car.v_ego = 20. / 3.6;
        for (distance, lane, expected) in [
            (21., false, Maneuver::LaneChange),
            (20., false, Maneuver::Turn),
            (0., false, Maneuver::Turn),
            (-1., false, Maneuver::LaneChange),
            (10., true, Maneuver::LaneChange),
        ] {
            input.navigation.x_dist_to_turn = distance;
            side.lane_available = lane;
            assert_eq!(
                classify(
                    &input,
                    &side,
                    false,
                    "turn right",
                    Maneuver::LaneChange,
                    true
                ),
                expected
            );
        }
    }

    #[test]
    fn a_blinker_below_lane_change_speed_turns_even_with_a_near_road_edge() {
        let mut side = SideState::new("left");
        side.dist_to_edge_far = 2.5; // centre line of a two-way road
        let mut input = Input::default();
        for (kph, expected) in [
            (15., Maneuver::Turn),
            (29., Maneuver::Turn),
            (35., Maneuver::None),
        ] {
            input.car.v_ego = kph / 3.6;
            // score: below 30 km/h (+1 only there) and no side lane seen (+1)
            let got = classify(&input, &side, true, "", Maneuver::None, false);
            assert_eq!(got, expected, "{kph}");
        }
        // already in the curb lane in navigation's turn phase: turns below 40
        // km/h near the turn point, unless a lane, a bay or a car is beside it
        for (kph, distance, lane, edge, bsd, expected) in [
            (35., 15., false, 0.7, 0, Maneuver::Turn),
            (45., 15., false, 0.7, 0, Maneuver::LaneChange),
            (35., 30., false, 0.7, 0, Maneuver::LaneChange),
            (35., 15., true, 0.7, 0, Maneuver::LaneChange),
            (35., 15., false, 1.6, 0, Maneuver::LaneChange),
            (35., 15., false, 0.7, 20, Maneuver::LaneChange),
        ] {
            input.car.v_ego = kph / 3.6;
            input.navigation.x_dist_to_turn = distance;
            side.lane_available = lane;
            side.dist_to_edge = edge;
            side.bsd_hold_counter = bsd;
            let got = classify(
                &input,
                &side,
                false,
                "turn right",
                Maneuver::LaneChange,
                false,
            );
            assert_eq!(got, expected, "{kph} {distance} lane {lane} {edge} {bsd}");
        }
        side.lane_available = false;
        side.bsd_hold_counter = 0;
        side.dist_to_edge_far = 5.;
        input.car.v_ego = 35. / 3.6;
        assert_eq!(
            classify(&input, &side, true, "", Maneuver::None, false),
            Maneuver::Turn
        );
    }
}

#[cfg(test)]
mod pocket_tests {
    use super::DesireHelper;
    use crate::types::{Config, Input, State};

    const N: usize = 33;

    /// Ego lane ±1.75 m. Before the pocket opens the left road edge (the
    /// centre-line bollards) is right next to the left line and no outer line
    /// is seen; once it opens a left lane 3.5 m wide appears.
    fn input(kph: f64, atc: &str, pocket_open: bool) -> Input {
        let mut input = Input {
            lateral_active: true,
            ..Input::default()
        };
        input.car.v_ego = kph / 3.6;
        input.car.drive = true;
        input.car.turn_signal_driver_valid = true;
        input.navigation.atc_type = atc.into();
        input.navigation.x_dist_to_turn = 45.;
        let line = |y: f64| vec![y; N];
        input.model.lane_lines = [line(-5.25), line(-1.75), line(1.75), line(5.25)];
        input.model.lane_line_probs = [if pocket_open { 0.9 } else { 0.0 }, 0.9, 0.9, 0.0];
        input.model.road_edges = [line(if pocket_open { -5.6 } else { -2.0 }), line(5.6)];
        input.model.orientation_rate_z = vec![0.; N];
        input
    }

    fn step(helper: &mut DesireHelper, input: &Input) {
        helper
            .update(input, Config::default, |_| None)
            .expect("valid model");
    }

    fn run(helper: &mut DesireHelper, input: &Input, frames: usize) {
        for _ in 0..frames {
            step(helper, input);
        }
    }

    /// The approach to 단계사거리 on route 00000ccb, then the pocket opening.
    fn waiting_below_lane_change_speed(atc: &str) -> DesireHelper {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &input(65., atc, false), 40);
        assert_eq!(
            helper.lane_change_state,
            State::PreLaneChange,
            "{atc} at 65 km/h"
        );
        run(&mut helper, &input(29., atc, false), 40);
        helper
    }

    /// Route 00000ccf, 202 s: at 25 km/h the card's SPAS lamp lit 40 ms
    /// after it journalled ownership; read once a second, the lamp passed as
    /// the driver's lever, the request stopped being a turn pocket and the
    /// below-30 km/h rule cancelled it 0.1 s after it began.
    #[test]
    fn the_commas_own_lamp_does_not_cancel_a_slow_turn_lane_request() {
        let mut helper = DesireHelper::new(true, None);
        let mut now = 100.;
        let mut frame = |helper: &mut DesireHelper, lamp: bool, journal: Option<(f64, i64)>| {
            now += 0.05;
            let mut input = input(25., "atc left", false);
            input.indicator.now = now;
            input.indicator.valid = true;
            input.indicator.journal = journal;
            input.car.left_blinker = lamp;
            step(helper, &input);
            now
        };
        let mut last = 0.;
        for _ in 0..3 {
            last = frame(&mut helper, false, None);
        }
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        assert_ne!(helper.frame % 20, 0, "not on a config frame");
        // The card starts SPAS and journals ownership; the lamp follows.
        let stamp = last + 0.01;
        frame(&mut helper, false, Some((stamp, 1)));
        for _ in 0..40 {
            frame(&mut helper, true, Some((stamp, 1)));
        }
        assert_eq!(
            helper.lane_change_state,
            State::PreLaneChange,
            "still waiting for the pocket"
        );
    }

    #[test]
    fn a_turn_lane_request_keeps_waiting_below_lane_change_speed() {
        let helper = waiting_below_lane_change_speed("atc left");
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        let mut helper = waiting_below_lane_change_speed("atc left");
        run(&mut helper, &input(0., "atc left", false), 100);
        assert_eq!(
            helper.lane_change_state,
            State::PreLaneChange,
            "stopped at the light"
        );
    }

    #[test]
    fn the_left_pocket_starts_by_itself_once_it_opens() {
        let mut helper = waiting_below_lane_change_speed("atc left");
        let mut started = false;
        for _ in 0..40 {
            step(&mut helper, &input(20., "atc left", true));
            started |= helper.lane_change_state == State::Starting && helper.desire == 3;
        }
        assert!(started, "laneChangeLeft without a steering nudge");
    }

    /// Route 00000cf5, 120 s: a one-touch to the right beside a car. The card's
    /// SPAS took over the lamp as the lever came back and journalled it; the
    /// request was dropped 0.2 s after the press and the driver steered across.
    fn tapped(solo: bool, frames: usize, alongside: usize) -> (DesireHelper, Option<usize>) {
        let mut helper = DesireHelper::new(true, None);
        run(&mut helper, &middle_lane(60., ""), 10);
        let mut started = None;
        for i in 0..frames {
            let mut input = middle_lane(60., "");
            input.indicator.now = 100. + i as f64 * 0.05;
            input.indicator.valid = true;
            input.indicator.journal_solo = solo;
            // pressed for 0.15 s; the comma journals the lamp as it is released
            input.car.stalk_counts = [0, 1];
            input.car.blinker_lever = u8::from(i < 3);
            input.car.right_blinker = i >= 1;
            input.car.can_valid = true;
            input.car.right_blindspot = i < alongside;
            input.indicator.journal = (i >= 3).then_some((100.15, 2));
            step(&mut helper, &input);
            if helper.lane_change_state == State::Starting && started.is_none() {
                started = Some(i);
            }
        }
        (helper, started)
    }

    #[test]
    fn the_drivers_press_survives_the_comma_keeping_its_lamp_lit() {
        // the car alongside leaves after 1 s: the change starts
        let (_, started) = tapped(true, 75, 20);
        assert!(started.is_some_and(|i| i > 20), "{started:?}");
        // it stays alongside: the request ends with the one-touch, 4 s on
        let (helper, started) = tapped(true, 75, 999);
        assert_eq!(started, None);
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        let (helper, started) = tapped(true, 100, 999);
        assert_eq!(started, None);
        assert_eq!(helper.lane_change_state, State::Off);
        // and does not come back while the lamp is still the comma's
        assert_eq!(tapped(true, 140, 110).1, None);
    }

    #[test]
    fn one_press_is_one_lane_change() {
        // the lamp stays lit by the comma after the change: no second one
        let (helper, started) = tapped(true, 160, 0);
        assert!(started.is_some());
        assert_ne!(helper.lane_change_state, State::PreLaneChange);
    }

    #[test]
    fn an_unmasked_press_never_turns_and_never_cancels_atc_for_good() {
        let frame = |i: usize, kph: f64, atc: &str, side: u8| {
            let mut input = middle_lane(kph, atc);
            input.indicator.now = 100. + i as f64 * 0.05;
            input.indicator.valid = true;
            input.indicator.journal_solo = true;
            input.indicator.journal = Some((99.9, 3));
            input.car.can_valid = true;
            input.car.stalk_counts = [u8::from(side == 1), u8::from(side == 2)];
            input.car.left_blinker = side == 1;
            input.car.right_blinker = side == 2;
            input
        };
        // 29 km/h: hidden, no turn; 31 km/h braking: a lane change waits, no turn
        for (kph, waits) in [(29., false), (31., true)] {
            let mut helper = DesireHelper::new(true, None);
            step(&mut helper, &frame(0, kph, "", 0));
            for i in 1..20 {
                let mut input = frame(i, kph, "", 2);
                input.car.a_ego = -1.5;
                input.model.desire_state[2] = 0.5;
                input.model.road_edges[1] = vec![2.2; N];
                input.model.lane_line_probs[3] = 0.;
                step(&mut helper, &input);
                assert!(!matches!(helper.desire, 1 | 2), "{kph} turned");
            }
            assert_eq!(
                helper.lane_change_state == State::PreLaneChange,
                waits,
                "{kph}"
            );
        }
        // a left tap just before "atc right": ATC yields, then asks again
        let mut helper = DesireHelper::new(true, None);
        step(&mut helper, &frame(0, 60., "", 0));
        let mut left = frame(1, 60., "", 1);
        left.car.left_blindspot = true;
        step(&mut helper, &left);
        let mut left = frame(2, 60., "atc right", 1);
        left.car.left_blindspot = true;
        step(&mut helper, &left);
        assert_ne!(helper.atc_active, 2);
    }

    #[test]
    fn a_press_seen_while_the_comma_may_move_the_lever_is_not_the_drivers() {
        // the masked lamp was lit by tapping the lever on B-CAN: its echo
        // raises the counter too
        for (solo, expected) in [(false, 0), (true, 2)] {
            let mut helper = DesireHelper::new(true, None);
            let mut input = middle_lane(60., "");
            input.indicator.now = 100.;
            input.indicator.valid = true;
            input.indicator.journal_solo = solo;
            input.indicator.journal = Some((99.99, 2));
            input.car.can_valid = true;
            step(&mut helper, &input);
            input.indicator.now = 100.1;
            input.car.stalk_counts = [0, 1];
            input.car.right_blinker = true;
            step(&mut helper, &input);
            assert_eq!(helper.driver_blinker_state, expected, "solo {solo}");
        }
    }

    #[test]
    fn a_turn_enters_an_opening_pocket_once_then_turns() {
        let mut helper = waiting_below_lane_change_speed("atc left");
        // 포켓이 열리기 전에 회전 단계가 됨 → 직진 차로에서 회전 desire 대신 포켓을 기다림
        run(&mut helper, &input(20., "turn left", false), 10);
        assert!(!helper.pocket_done);
        let mut started = false;
        for _ in 0..40 {
            step(&mut helper, &input(20., "turn left", true));
            started |= helper.lane_change_state == State::Starting && helper.desire == 3;
        }
        assert!(started, "pocket lane change in the turn phase");
        assert!(helper.pocket_done);
    }

    #[test]
    fn a_navigation_turn_desire_waits_for_the_turn_point_but_the_blinker_does_not() {
        for (kind, info, side, far, near) in [
            ("turn left", 1, 1, 34., 18.),
            ("turn right", 2, 2, 22., 15.),
        ] {
            let mut helper = DesireHelper::new(false, None);
            let mut wait = input(20., kind, false);
            wait.navigation.x_turn_info = info;
            wait.navigation.x_dist_to_turn = far;
            run(&mut helper, &wait, 40);
            assert_eq!(helper.desire, 0, "{kind}: no desire at {far} m");
            assert_eq!(helper.turn_near_wait, side, "{kind}: waiting side");
            assert_eq!(
                helper.auto_turn_signal, side,
                "{kind}: the lamp while waiting"
            );
            let mut near_input = wait.clone();
            near_input.navigation.x_dist_to_turn = near;
            run(&mut helper, &near_input, 5);
            assert_eq!(helper.desire, side, "{kind}: desire at {near} m");
            // TMAP's distance jumps back out (00000cfa segment 2: 9 m -> 26 m):
            // the open turn stays open.
            run(&mut helper, &wait, 5);
            assert_eq!(helper.desire, side, "{kind}: kept after a distance jump");
        }
    }

    #[test]
    fn a_left_turn_waits_while_the_noo_model_sees_the_centre_line() {
        let mut helper = DesireHelper::new(false, None);
        let mut near = input(20., "turn left", false);
        near.navigation.x_turn_info = 1;
        near.navigation.x_dist_to_turn = 18.;
        near.navigation.stop_line_m = Some(3.);
        near.navigation.noo_turn_lines = Some([true, false]);
        run(&mut helper, &near, 10);
        assert_eq!(
            helper.desire, 0,
            "stop line reached but the yellow line is still on the left"
        );
        assert!(helper.noo_turn_held);
        // The centre line ends: into the junction.
        near.navigation.noo_turn_lines = Some([false, false]);
        run(&mut helper, &near, 2);
        assert_eq!(helper.desire, 1);

        // TMAP's turn point lets it go whatever the line.
        let mut helper = DesireHelper::new(false, None);
        let mut at = input(20., "turn left", false);
        at.navigation.x_turn_info = 1;
        at.navigation.x_dist_to_turn = 0.;
        at.navigation.noo_turn_lines = Some([true, true]);
        run(&mut helper, &at, 3);
        assert_eq!(helper.desire, 1);

        // A right turn: the left yellow line does not matter.
        let mut helper = DesireHelper::new(false, None);
        let mut right = input(20., "turn right", false);
        right.navigation.x_turn_info = 2;
        right.navigation.x_dist_to_turn = 5.;
        right.navigation.noo_turn_lines = Some([true, false]);
        run(&mut helper, &right, 3);
        assert_eq!(helper.desire, 2);
    }

    #[test]
    fn a_right_turn_waits_beside_a_slip_lane_island_until_well_past_the_point() {
        // In the slip lane: the island's solid edge on the right, TMAP's point
        // passed by 10 m. Blinker on, no turn desire.
        let mut helper = DesireHelper::new(false, None);
        let mut slip = input(20., "turn right", false);
        slip.navigation.x_turn_info = 2;
        slip.navigation.x_dist_to_turn = -10.;
        slip.navigation.noo_turn_lines = Some([false, true]);
        run(&mut helper, &slip, 10);
        assert_eq!(helper.desire, 0);
        assert!(helper.noo_turn_held);
        // The island ends: the turn desire.
        slip.navigation.noo_turn_lines = Some([false, false]);
        run(&mut helper, &slip, 2);
        assert_eq!(helper.desire, 2);
        // An edge that never ends: 20 m past the point it goes anyway.
        let mut helper = DesireHelper::new(false, None);
        let mut edge = input(20., "turn right", false);
        edge.navigation.x_turn_info = 2;
        edge.navigation.x_dist_to_turn = -21.;
        edge.navigation.noo_turn_lines = Some([false, true]);
        run(&mut helper, &edge, 3);
        assert_eq!(helper.desire, 2);
    }

    #[test]
    fn a_seen_stop_line_holds_the_turn_desire_until_the_car_reaches_it() {
        let mut helper = DesireHelper::new(false, None);
        let mut near = input(20., "turn left", false);
        near.navigation.x_turn_info = 1;
        // TMAP alone would open at 18 m; the stop line is still 15 m ahead
        near.navigation.x_dist_to_turn = 18.;
        near.navigation.stop_line_m = Some(15.);
        run(&mut helper, &near, 20);
        assert_eq!(helper.desire, 0, "stop line 15 m ahead");
        near.navigation.stop_line_m = Some(3.);
        run(&mut helper, &near, 2);
        assert_eq!(helper.desire, 1, "at the stop line");

        // last seen 7 m ahead, then under the bonnet: reached after 0.3 s
        let mut helper = DesireHelper::new(false, None);
        let mut gone = input(20., "turn left", false);
        gone.navigation.x_turn_info = 1;
        gone.navigation.x_dist_to_turn = 25.;
        gone.navigation.stop_line_m = Some(7.);
        run(&mut helper, &gone, 10);
        assert_eq!(helper.desire, 0);
        gone.navigation.stop_line_m = None;
        run(&mut helper, &gone, 3);
        assert_eq!(helper.desire, 0, "lost for a moment");
        run(&mut helper, &gone, 5);
        assert_eq!(helper.desire, 1, "went under the bonnet");

        // another junction's line (TMAP's point 50 m past it) is not used
        let mut helper = DesireHelper::new(false, None);
        let mut other = input(20., "turn left", false);
        other.navigation.x_turn_info = 1;
        other.navigation.x_dist_to_turn = 52.;
        other.navigation.stop_line_m = Some(2.);
        run(&mut helper, &other, 10);
        assert_eq!(helper.desire, 0, "other junction's stop line");
    }

    #[test]
    fn a_turn_without_a_pocket_gives_the_turn_desire() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &input(20., "turn left", false), 40);
        assert_eq!(helper.desire, 1, "turnLeft");
        assert!(!helper.pocket_done);
    }

    #[test]
    fn a_nudge_does_not_start_a_closed_pocket_too_slow_or_with_the_blind_spot_lit() {
        for (kph, open, blindspot, why) in [
            (20., false, false, "pocket not open"),
            (8., true, false, "below walking pace"),
            (20., true, true, "blind spot"),
        ] {
            let mut helper = waiting_below_lane_change_speed("atc left");
            // 좌측도 스스로 시작하므로 기다리는 동안에도 같은 조건(사각지대 포함)을 건다.
            let mut wait = input(kph, "atc left", open);
            wait.car.left_blindspot = blindspot;
            run(&mut helper, &wait, 20);
            assert_ne!(
                helper.lane_change_state,
                State::Starting,
                "{why} (no nudge)"
            );
            let mut nudge = input(kph, "atc left", open);
            nudge.car.left_blindspot = blindspot;
            nudge.car.steering_pressed = true;
            nudge.car.steering_torque = 1.;
            run(&mut helper, &nudge, 5);
            assert_ne!(helper.lane_change_state, State::Starting, "{why}");
        }
    }

    fn turning(kph: f64, atc: &str, rate: f64, wheel: f64) -> Input {
        turning_ahead(kph, atc, rate, rate * 0.5, wheel)
    }

    /// The model's yaw rate now (`rate`) and from 1 s ahead (`ahead`).
    fn turning_ahead(kph: f64, atc: &str, rate: f64, ahead: f64, wheel: f64) -> Input {
        let mut input = input(kph, atc, false);
        input.model.orientation_rate_z =
            (0..N).map(|i| if i < 10 { rate } else { ahead }).collect();
        input.car.steering_angle_deg = wheel;
        input
    }

    /// Three lanes, the car in the middle: a lane already exists on both sides.
    fn middle_lane(kph: f64, atc: &str) -> Input {
        let mut input = input(kph, atc, false);
        input.model.lane_line_probs = [0.9; 4];
        input.model.road_edges = [vec![-8.75; N], vec![8.75; N]];
        input
    }

    #[test]
    fn ccnc_yellow_only_vetoes_missing_camera_color_in_mode_zero() {
        let mut helper = DesireHelper::new(false, None);
        let mut car = middle_lane(60., "");
        run(&mut helper, &car, 25);
        assert!(helper.lane_change_available_left && helper.lane_change_available_right);
        for (mode, camera, fresh, left) in [
            (0, 0, Some("yellow"), false),
            (0, 0, None, false),
            (0, 0, Some("white"), true),
            (0, 10, Some("yellow"), true),
            (0, 20, Some("white"), false),
            (1, 0, Some("yellow"), true),
            (1, 1, Some("white"), false),
        ] {
            helper.config.line_check = mode;
            car.car.left_lane_line = camera;
            helper.set_lane_colors(Some([fresh, None]));
            step(&mut helper, &car);
            assert_eq!(helper.lane_change_available_left, left);
            assert!(helper.lane_change_available_right);
            assert_eq!(helper.left.lane_line_info_raw, camera);
            assert!(!helper.left.lane_line_info_edge_detect);
        }
    }

    #[test]
    fn ccnc_yellow_blocks_atc_geometry_and_matching_blinker_until_white() {
        for cue in ["atc left", "fork left"] {
            for driver in [false, true] {
                let mut h = DesireHelper::new(false, None);
                let mut started = false;
                for f in 0..150 {
                    let turn = if f < 10 { "" } else { cue };
                    let mut car = merging(70., turn, driver || f >= 70, f == 30);
                    car.car.left_blinker = driver && f >= 85;
                    car.indicator.now = f64::from(f) * 0.05;
                    let color = if f < 95 { "yellow" } else { "white" };
                    h.set_lane_colors(Some([Some(color), None]));
                    step(&mut h, &car);
                    if h.lane_change_state == State::Starting {
                        assert!(f >= 95, "{cue}, driver={driver}, frame={f}");
                        started = true;
                        break;
                    }
                }
                assert!(
                    started,
                    "{cue}, driver={driver}: white must release the veto"
                );
            }
        }
    }

    #[test]
    fn ccnc_yellow_wait_only_extends_live_observations() {
        let mut h = DesireHelper::new(false, None);
        let mut car = middle_lane(60., "");
        let mut test = |h: &mut DesireHelper, now, yellow, blinker| {
            car.indicator.now = now;
            car.car.left_blinker = blinker;
            h.set_lane_colors(Some([if yellow { Some("yellow") } else { None }, None]));
            h.recognised_yellow(&car)[0]
        };
        assert!(test(&mut h, 1., true, false));
        assert!(test(&mut h, 6., false, true));
        h.lane_change_state = State::PreLaneChange;
        assert!(test(&mut h, 10., false, false));
        assert!(!test(&mut h, 15.001, false, true));
        assert!(test(&mut h, 16., true, true));
        h.crossing.since = 0.;
        assert!(!test(&mut h, 17., false, true));
        h.crossing.since = -1.;
        assert!(test(&mut h, 18., true, false));
        h.set_lane_colors(None);
        assert_eq!(h.recognised_yellow(&car), [false; 2]);
    }

    #[test]
    fn invalid_car_data_cannot_prove_bsd_or_start_a_change() {
        for (can_valid, sensors_invalid, driving_gear) in [
            (false, false, true),
            (true, true, true),
            (true, false, false),
        ] {
            let mut helper = DesireHelper::new(false, None);
            helper.config.atc_without_bsd = true;
            run(&mut helper, &middle_lane(60., ""), 10);
            let mut input = middle_lane(60., "atc right");
            input.car.can_valid = can_valid;
            input.car.vehicle_sensors_invalid = sensors_invalid;
            input.car.driving_gear = driving_gear;
            input.car.right_blindspot = true;
            step(&mut helper, &input);
            assert_eq!(helper.bsd_seen, [false, false]);
            input.car.right_blindspot = false;
            for _ in 0..60 {
                step(&mut helper, &input);
                assert_ne!(helper.lane_change_state, State::Starting);
            }
        }
    }

    #[test]
    fn an_atc_change_into_an_existing_lane_waits_for_working_bsd() {
        let mut helper = DesireHelper::new(false, None);
        // the lane-line type's first-frame edge passes before navigation asks
        run(&mut helper, &middle_lane(60., ""), 10);
        run(&mut helper, &middle_lane(60., "atc right"), 60);
        assert_eq!(
            helper.lane_change_state,
            State::PreLaneChange,
            "no BSD seen: the driver's nudge starts it"
        );
        // the car's right BSD lights once (a car passing), then clears
        let mut lit = middle_lane(60., "atc right");
        lit.car.right_blindspot = true;
        run(&mut helper, &lit, 2);
        let mut started = false;
        for _ in 0..80 {
            step(&mut helper, &middle_lane(60., "atc right"));
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(started, "BSD seen working: automatic");
    }

    #[test]
    fn an_atc_change_to_an_existing_left_lane_always_waits_for_the_nudge() {
        let mut helper = DesireHelper::new(false, None);
        helper.config.atc_without_bsd = true;
        let mut started = false;
        for frame in 0..90 {
            let atc = if frame < 10 { "" } else { "atc left" };
            step(&mut helper, &middle_lane(60., atc));
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(!started, "the left lane may be the oncoming one");
        let mut nudge = middle_lane(60., "atc left");
        nudge.car.steering_pressed = true;
        nudge.car.steering_torque = 1.;
        for _ in 0..20 {
            step(&mut helper, &nudge);
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(started, "the driver's nudge starts it");
    }

    fn guided(mut input: Input, count: i64, current: i64, on_route: &[i64]) -> Input {
        input.navigation.lane_count = count;
        input.navigation.current_lane = current;
        input.navigation.lanes_on_route = on_route.to_vec();
        input.navigation.lane_distance = 150.;
        input.navigation.x_dist_to_turn = 150.;
        input
    }

    fn starts_by_itself(helper: &mut DesireHelper, make: impl Fn(&str) -> Input) -> bool {
        let mut started = false;
        for frame in 0..90 {
            step(helper, &make(if frame < 10 { "" } else { "atc left" }));
            started |= helper.lane_change_state == State::Starting;
        }
        started
    }

    #[test]
    fn tmap_lane_two_or_more_lets_a_left_atc_change_start_by_itself() {
        let mut helper = DesireHelper::new(false, None);
        helper.config.atc_without_bsd = true;
        assert!(starts_by_itself(&mut helper, |atc| guided(
            middle_lane(60., atc),
            3,
            2,
            &[1]
        )));
    }

    #[test]
    fn lanes_on_the_right_or_outside_the_road_cannot_authorize_an_auto_left() {
        for route in [vec![3], vec![0, 4], vec![-1]] {
            let mut helper = DesireHelper::new(false, None);
            helper.config.atc_without_bsd = true;
            let started = starts_by_itself(&mut helper, |atc| {
                guided(middle_lane(60., atc), 3, 2, &route)
            });
            assert!(!started, "route lanes {route:?}");
        }
    }

    #[test]
    fn tmap_lane_one_keeps_a_left_atc_change_waiting_for_the_nudge() {
        let mut helper = DesireHelper::new(false, None);
        helper.config.atc_without_bsd = true;
        assert!(!starts_by_itself(&mut helper, |atc| guided(
            middle_lane(60., atc),
            2,
            1,
            &[2]
        )));
    }

    #[test]
    fn already_in_a_route_lane_no_atc_lane_change_is_requested() {
        let mut helper = DesireHelper::new(false, None);
        helper.config.atc_without_bsd = true;
        for frame in 0..90 {
            let atc = if frame < 10 { "" } else { "atc left" };
            step(&mut helper, &guided(middle_lane(60., atc), 3, 2, &[1, 2]));
            assert_eq!(helper.lane_change_state, State::Off, "frame {frame}");
        }
        // guidance about another point (300 m away from the turn) is not used
        let mut far = DesireHelper::new(false, None);
        far.config.atc_without_bsd = true;
        let started = starts_by_itself(&mut far, |atc| {
            let mut input = guided(middle_lane(60., atc), 3, 2, &[1, 2]);
            input.navigation.lane_distance = 450.;
            input
        });
        assert!(!started, "unmatched guidance: left still needs the nudge");
    }

    #[test]
    fn no_pocket_lane_change_inside_the_junction() {
        let mut helper = DesireHelper::new(false, None);
        let mut near = input(20., "turn left", false);
        near.navigation.x_dist_to_turn = 20.;
        run(&mut helper, &near, 10);
        let mut open = input(20., "turn left", true);
        open.navigation.x_dist_to_turn = 20.;
        let mut started = false;
        for _ in 0..40 {
            step(&mut helper, &open);
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(!started, "20 m from the turn point");
    }

    /// On-ramp merge: carrot-man asks "merge left" from the ramp. The ramp
    /// has no lane on the left (barrier, solid line), then the acceleration
    /// lane runs beside the main line.
    fn merging(kph: f64, kind: &str, open: bool, left_bsd: bool) -> Input {
        let mut input = if open {
            middle_lane(kph, kind)
        } else {
            input(kph, kind, false)
        };
        input.car.left_blindspot = left_bsd;
        input
    }

    #[test]
    fn an_on_ramp_merge_waits_silently_then_changes_left_by_itself() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &merging(70., "", false, false), 10);
        for frame in 0..60 {
            step(&mut helper, &merging(70., "merge left", false, frame == 30));
            assert_eq!(
                helper.lane_change_state,
                State::Off,
                "frame {frame}: no lane yet"
            );
            assert_eq!(helper.atc_active, 0, "frame {frame}: silent on the ramp");
        }
        let mut started = false;
        for _ in 0..80 {
            step(&mut helper, &merging(80., "merge left", true, false));
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(
            started,
            "the main line's lane beside: into it, no TMAP lane guidance needed"
        );
    }

    #[test]
    fn an_atc_left_without_lane_guidance_still_waits_for_the_driver() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &merging(80., "", true, false), 10);
        run(&mut helper, &merging(80., "atc left", true, true), 2);
        let mut started = false;
        for _ in 0..80 {
            step(&mut helper, &merging(80., "atc left", true, false));
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(!started, "an oncoming lane may lie beyond the left line");
    }

    #[test]
    fn an_on_ramp_merge_changes_one_lane_only() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &merging(80., "", true, false), 10);
        run(&mut helper, &merging(80., "merge left", true, true), 2);
        helper.merge_done = true; // the change into the main line finished
        for frame in 0..80 {
            step(&mut helper, &merging(90., "merge left", true, false));
            assert_eq!(helper.lane_change_state, State::Off, "frame {frame}");
        }
        // a new merge (the kind changes) asks again
        run(&mut helper, &merging(90., "", true, false), 2);
        assert!(!helper.merge_done);
    }

    #[test]
    fn atc_lane_change_no_bsd_starts_without_seeing_bsd() {
        let mut helper = DesireHelper::new(false, None);
        // the setting as the device reads it (every 100 frames)
        helper.config.atc_without_bsd = true;
        let mut started = false;
        for frame in 0..90 {
            let atc = if frame < 10 { "" } else { "atc right" };
            step(&mut helper, &middle_lane(60., atc));
            started |= helper.lane_change_state == State::Starting;
        }
        assert!(started, "AtcLaneChangeNoBsd=1: automatic without BSD");
    }

    #[test]
    fn a_turn_keeps_its_desire_past_80_degrees_until_the_car_has_turned() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &input(20., "turn left", false), 20);
        assert_eq!(helper.desire, 1, "turnLeft");
        // 0.3 rad/s (17 deg/s), the wheel past 80 deg, the model's rate easing:
        // carrot cut the desire here; it now holds until 60 deg (~3.5 s)
        for frame in 0..60 {
            step(&mut helper, &turning(20., "turn left", 0.3, 120.));
            assert_eq!(helper.desire, 1, "frame {frame}: still turning");
        }
        // past 60 deg, while the model still plans to turn, it holds
        run(&mut helper, &turning(20., "turn left", 0.3, 120.), 20);
        assert_eq!(helper.desire, 1, "the model still turning a second ahead");
        // the model straightening a second ahead: the 80 deg rule ends it
        run(
            &mut helper,
            &turning_ahead(20., "turn left", 0.3, 0.05, 120.),
            3,
        );
        assert_eq!(helper.desire, 0, "turn finished");
    }

    #[test]
    fn a_held_turn_ends_when_the_model_straightens_past_60_degrees() {
        let mut helper = DesireHelper::new(false, None);
        // 0.3 rad/s x 3 s ~ 52 deg with navigation, then navigation drops
        run(&mut helper, &turning(20., "turn right", -0.3, -60.), 60);
        assert_eq!(helper.desire, 2);
        // to ~95 deg the model keeps turning: held past 60 deg (carrot ended here)
        for frame in 0..40 {
            step(&mut helper, &turning(20., "none", -0.3, -60.));
            assert_eq!(helper.desire, 2, "frame {frame}: still turning");
        }
        // the exit road ahead: the model's rate a second ahead falls
        step(&mut helper, &turning_ahead(20., "none", -0.3, -0.03, -60.));
        assert_eq!(helper.desire, 0, "done");
        // and nothing holds a turn past 150 deg
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &turning(20., "turn right", -0.3, -60.), 60);
        let mut held = 0;
        for _ in 0..200 {
            step(&mut helper, &turning(20., "none", -0.5, -60.));
            held += usize::from(helper.desire == 2);
        }
        assert!(held < 200 && helper.desire == 0, "held {held} frames");
    }

    #[test]
    fn a_turn_in_progress_survives_navigation_dropping_to_none() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &turning(20., "turn right", -0.3, -60.), 30); // 0.3 rad/s x 1.5 s ~ 26 deg
        assert_eq!(helper.desire, 2, "turnRight");
        run(&mut helper, &turning(20., "none", -0.3, -60.), 20);
        assert_eq!(helper.desire, 2, "held through navigation's none");
        // the driver steering against the turn releases it at once
        let mut against = turning(20., "none", -0.3, -60.);
        against.car.steering_pressed = true;
        against.car.steering_torque = 1.;
        step(&mut helper, &against);
        assert_eq!(helper.desire, 0, "released by the driver");
    }

    #[test]
    fn sport_and_manual_gears_allow_lane_changes_and_turns() {
        let mut helper = DesireHelper::new(false, None);
        helper.config.need_torque = 1;
        let mut frame = middle_lane(60., "");
        frame.car.drive = false;
        run(&mut helper, &frame, 20);
        frame.car.left_blinker = true;
        frame.car.blinker_lever = 1;
        run(&mut helper, &frame, 20);
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        frame.car.steering_pressed = true;
        frame.car.steering_torque = 1.;
        let started = (0..60).any(|_| {
            step(&mut helper, &frame);
            helper.lane_change_state == State::Starting
        });
        assert!(started);

        let mut helper = DesireHelper::new(false, None);
        let mut frame = turning(20., "turn right", -0.3, -60.);
        frame.car.drive = false;
        run(&mut helper, &frame, 30);
        assert_eq!(helper.desire, 2);
    }

    #[test]
    fn a_held_turn_cannot_reappear_after_cancellation_or_bad_input() {
        for reason in ["trailer", "off", "can", "sensors", "gear", "yaw", "lat"] {
            let mut helper = DesireHelper::new(false, None);
            run(&mut helper, &turning(20., "turn right", -0.3, -60.), 30);
            assert_eq!(helper.desire, 2);
            let mut frame = turning(20., "turn right", -0.3, -60.);
            match reason {
                "trailer" => frame.car.trailer_connected = true,
                "off" => helper.desire_disable_count = 1,
                "can" => frame.car.can_valid = false,
                "sensors" => frame.car.vehicle_sensors_invalid = true,
                "gear" => frame.car.driving_gear = false,
                "yaw" => frame.model.orientation_rate_z[0] = f64::NAN,
                _ => frame.lateral_active = false,
            }
            step(&mut helper, &frame);
            assert_eq!(helper.desire, 0, "{reason}");
            assert_eq!(helper.auto_turn_signal, 0, "{reason}");
            assert_eq!(helper.lane_change_direction, 0, "{reason}");
            assert_eq!(helper.turn_hold_heading, 0., "{reason}");
            helper.desire_disable_count = 0;
            step(&mut helper, &turning(20., "none", -0.3, -60.));
            assert_eq!(helper.desire, 0, "{reason}");
        }
    }

    #[test]
    fn ev4_waits_one_frame_for_direction_and_never_requests_an_idle_turn() {
        for side in [1, 2] {
            let mut helper = DesireHelper::new(false, None).with_ev4(true);
            let mut frame = middle_lane(60., "none");
            frame.ev4 = Some(Default::default());
            run(&mut helper, &frame, 10);
            frame.car.left_blinker = side == 1;
            frame.car.right_blinker = side == 2;
            step(&mut helper, &frame);
            assert_eq!(helper.lane_change_state, State::PreLaneChange);
            assert_eq!(helper.lane_change_direction, 0);
            assert_eq!(helper.desire, 0);
            step(&mut helper, &frame);
            assert_eq!(helper.lane_change_direction, side);
            frame.lateral_active = false;
            step(&mut helper, &frame);
            assert_eq!(helper.lane_change_direction, 0);
            assert_eq!(helper.desire, 0);
        }
    }

    #[test]
    fn pre_lane_change_has_a_direction_on_the_first_frame() {
        for (kind, direction) in [("atc left", 1), ("atc right", 2)] {
            let mut helper = atc_ready();
            helper.turn_hold_side = 3 - direction;
            helper.turn_hold_heading = 25.;
            let frame = middle_lane(60., kind);
            for _ in 0..20 {
                step(&mut helper, &frame);
                if helper.lane_change_state == State::PreLaneChange {
                    break;
                }
            }
            assert_eq!(helper.lane_change_state, State::PreLaneChange, "{kind}");
            assert_eq!(helper.lane_change_direction, direction, "{kind}");
            assert_eq!(helper.turn_hold_side, 0, "{kind}");
            assert_eq!(helper.desire, 0, "{kind}");
        }
    }

    #[test]
    fn a_turn_that_never_started_is_not_held() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &turning(20., "turn left", 0.0, 0.), 30);
        assert_eq!(helper.desire, 1);
        run(&mut helper, &turning(20., "none", 0.0, 0.), 3);
        assert_eq!(helper.desire, 0, "nothing to hold below 5 deg");
    }

    #[test]
    fn a_fork_lane_change_still_ends_below_lane_change_speed() {
        let mut helper = DesireHelper::new(false, None);
        run(&mut helper, &input(65., "fork left", false), 40);
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        run(&mut helper, &input(29., "fork left", false), 5);
        assert_eq!(helper.lane_change_state, State::Off);
    }

    fn atc_ready() -> DesireHelper {
        let mut helper = DesireHelper::new(false, None);
        helper.config.atc_without_bsd = true;
        run(&mut helper, &middle_lane(60., ""), 10);
        helper
    }

    #[test]
    fn an_atc_change_waits_while_the_noo_model_sees_a_solid_line_on_that_side() {
        let mut helper = atc_ready();
        helper.config.noo_line_guard = 1;
        let mut solid = middle_lane(60., "atc right");
        solid.navigation.noo_line_block = [false, true];
        for _ in 0..40 {
            step(&mut helper, &solid);
            assert_ne!(
                helper.lane_change_state,
                State::Starting,
                "solid on the right: waits"
            );
        }
        assert!(helper.noo_line_blocked);
        // The line on the other side does not matter.
        let mut left_only = middle_lane(60., "atc right");
        left_only.navigation.noo_line_block = [true, false];
        let mut started = false;
        for _ in 0..40 {
            step(&mut helper, &left_only);
            started |= helper.lane_change_state == State::Starting;
            if started {
                break;
            }
        }
        assert!(started, "dashed on the right: starts");
        assert!(!helper.noo_line_blocked);
    }

    #[test]
    fn the_noo_line_guard_leaves_the_driver_unless_set_to_two() {
        use crate::helper::noo_line_guarded;
        assert!(noo_line_guarded(1, false, [false, true], 2));
        assert!(!noo_line_guarded(1, true, [false, true], 2));
        assert!(noo_line_guarded(2, true, [false, true], 2));
        assert!(!noo_line_guarded(0, false, [true, true], 1));
        assert!(!noo_line_guarded(2, false, [false, true], 1));
    }

    #[test]
    fn a_car_alongside_before_the_line_makes_the_change_wait_again() {
        let mut helper = atc_ready();
        let mut started = false;
        for _ in 0..80 {
            step(&mut helper, &middle_lane(60., "atc right"));
            started |= helper.lane_change_state == State::Starting;
            if started {
                break;
            }
        }
        assert!(started, "a clear right lane starts by itself");
        let mut alongside = middle_lane(60., "atc right");
        alongside.car.right_blindspot = true;
        step(&mut helper, &alongside);
        assert_eq!(
            helper.lane_change_state,
            State::PreLaneChange,
            "waits, no desire"
        );
        assert_eq!(helper.desire, 0);
        // the driver pushing right overrides it, as at the start
        let mut pushed = alongside.clone();
        pushed.car.steering_pressed = true;
        pushed.car.steering_torque = -1.;
        run(&mut helper, &pushed, 3);
        assert_eq!(helper.lane_change_state, State::Starting);
    }

    /// A left change the model keeps asking for: its probability stays 0.5.
    /// The car's lane centre is `centre(k)` m right of it on frame k.
    fn keeps_going(centre: impl Fn(usize) -> f64, only_left_line: bool) -> Vec<State> {
        let mut helper = atc_ready();
        let mut states = Vec::new();
        for k in 0..140 {
            let mut input = middle_lane(60., "");
            input.car.left_blinker = k < 60;
            input.car.steering_pressed = (2..4).contains(&k);
            input.car.steering_torque = 1.;
            input.lane_change_prob = 0.5;
            let c = centre(k);
            input.model.lane_lines[1] = vec![c - 1.75; N];
            input.model.lane_lines[2] = vec![if only_left_line { 1.75 } else { c + 1.75 }; N];
            helper
                .update(&input, Config::default, |_| None)
                .expect("valid model");
            states.push(helper.lane_change_state);
        }
        states
    }

    #[test]
    fn a_change_ends_in_the_next_lane_even_if_the_model_keeps_asking() {
        // the car drifts left 1.5 m/s: the centre flips at frame 30
        let drift = |k: usize| {
            if k < 30 {
                0.05 * k as f64
            } else {
                0.05 * k as f64 - 3.5
            }
        };
        let states = keeps_going(drift, false);
        let started = states.iter().position(|s| *s == State::Starting).unwrap();
        let finished = states.iter().position(|s| *s == State::Finishing).unwrap();
        assert!(started < 30, "{started}");
        // 1.5 s (30 frames) after the flip
        assert!((59..=62).contains(&finished), "{finished}");
        // one line jumping alone (a misread) keeps the change going
        let states = keeps_going(drift, true);
        assert!(!states.contains(&State::Finishing), "{states:?}");
    }

    #[test]
    fn a_left_atc_change_is_retried_only_with_tmap_guidance() {
        for (current, expected) in [(0, false), (1, false), (3, true)] {
            let make = || {
                let input = middle_lane(60., "atc left");
                if current == 0 {
                    input
                } else {
                    guided(input, 4, current, &[2])
                }
            };
            let mut helper = atc_ready();
            run(&mut helper, &make(), 2);
            helper.lane_change_state = State::Off;
            helper.prev_desire_enabled = true;
            let mut waited = false;
            for _ in 0..70 {
                step(&mut helper, &make());
                waited |= helper.lane_change_state != State::Off;
            }
            assert_eq!(waited, expected, "lane {current}");
        }
    }

    #[test]
    fn a_fork_change_cancels_immediately_on_countersteer_or_fork_canceled_cue() {
        let keep = || Config {
            atc_without_bsd: true,
            ..Config::default()
        };
        let start = |helper: &mut DesireHelper| {
            for _ in 0..200 {
                helper
                    .update(&middle_lane(300., "fork right"), keep, |_| None)
                    .expect("valid model");
                if helper.lane_change_state == State::Starting {
                    return;
                }
            }
            panic!("the fork change never started");
        };
        let mut back = middle_lane(300., "fork right");
        back.car.steering_pressed = true;
        back.car.steering_torque = 1.;
        // Immediate single-frame countersteer cancel (origin/main fc3d9d1468, no 0.5 s hold).
        let mut helper = atc_ready();
        start(&mut helper);
        assert!(helper.atc_lane_change);
        helper.update(&back, keep, |_| None).expect("valid model");
        assert_eq!(helper.lane_change_state, State::Off);
        assert_eq!(helper.lane_change_direction, 0);
        assert_eq!(helper.desire, 0);
        assert_eq!(helper.atc_active, 2);
        assert!(helper.blinker_ignore);
        assert_eq!(helper.lane_change_ll_prob, 1.0);
        assert!(!helper.atc_lane_change);
        assert_eq!(helper.auto_turn_signal, 0);
        // Subsequent frames while fork cue stays on keep atc_active == 2 and blinker_ignore == true.
        for _ in 0..5 {
            helper
                .update(&middle_lane(300., "fork right"), keep, |_| None)
                .expect("valid model");
            assert_eq!(helper.lane_change_state, State::Off);
            assert_eq!(helper.atc_active, 2);
            assert!(helper.blinker_ignore);
            assert_eq!(helper.desire, 0);
        }
        // Once ATC cue drops to "none", atc_active and blinker_ignore reset cleanly.
        helper
            .update(&middle_lane(300., "none"), keep, |_| None)
            .expect("valid model");
        assert_eq!(helper.atc_active, 0);
        assert!(!helper.blinker_ignore);

        // Explicit "fork right canceled" cue during Finishing cancels before FSM transitions.
        let mut helper = atc_ready();
        start(&mut helper);
        let mut finish_in = middle_lane(300., "fork right");
        finish_in.lane_change_prob = 0.0;
        for _ in 0..40 {
            helper
                .update(&finish_in, keep, |_| None)
                .expect("valid model");
            if helper.lane_change_state == State::Finishing {
                break;
            }
        }
        assert_eq!(helper.lane_change_state, State::Finishing);
        assert!(helper.atc_lane_change);
        helper
            .update(&middle_lane(300., "fork right canceled"), keep, |_| None)
            .expect("valid model");
        assert_eq!(helper.lane_change_state, State::Off);
        assert_eq!(helper.lane_change_direction, 0);
        assert_eq!(helper.atc_active, 2);
        assert!(helper.blinker_ignore);
        assert_eq!(helper.lane_change_ll_prob, 1.0);
        assert!(!helper.next_lane_change);
        // One-frame skewed "fork right" after cancellation stays suppressed.
        helper
            .update(&middle_lane(300., "fork right"), keep, |_| None)
            .expect("valid model");
        assert_eq!(helper.lane_change_state, State::Off);
        assert_eq!(helper.atc_active, 2);
        assert!(helper.blinker_ignore);
    }

    #[test]
    fn an_executing_atc_change_cancelled_by_countersteer_stays_suppressed_until_cue_drops() {
        let mut helper = atc_ready();
        let keep = || Config {
            atc_without_bsd: true,
            ..Config::default()
        };
        let mut started = false;
        for _ in 0..200 {
            helper
                .update(&middle_lane(60., "atc right"), keep, |_| None)
                .expect("valid model");
            if helper.lane_change_state == State::Starting {
                started = true;
                break;
            }
        }
        assert!(started && helper.atc_lane_change);
        let mut back = middle_lane(60., "atc right");
        back.car.steering_pressed = true;
        back.car.steering_torque = 1.;
        helper.update(&back, keep, |_| None).expect("valid model");
        assert_eq!(helper.lane_change_state, State::Off);
        assert_eq!(helper.atc_active, 2);
        assert!(helper.blinker_ignore);
        for _ in 0..300 {
            helper
                .update(&middle_lane(60., "atc right"), keep, |_| None)
                .expect("valid model");
            assert_eq!(helper.lane_change_state, State::Off);
            assert_eq!(helper.atc_active, 2);
            assert!(helper.blinker_ignore);
        }
    }

    #[test]
    fn non_ev4_executing_atc_cancels_on_countersteer_after_live_cue_drops() {
        let mut helper = atc_ready();
        let keep = || Config {
            atc_without_bsd: true,
            ..Config::default()
        };
        let mut started = false;
        for _ in 0..200 {
            helper
                .update(&middle_lane(60., "atc right"), keep, |_| None)
                .expect("valid model");
            if helper.lane_change_state == State::Starting {
                started = true;
                break;
            }
        }
        assert!(started && !helper.ev4_enabled && helper.lane_change_direction == 2);

        // Live ATC cue drops to "none" (blinker == 0): maneuver continues without torque.
        helper
            .update(&middle_lane(60., "none"), keep, |_| None)
            .expect("valid model");
        assert_eq!(helper.lane_change_state, State::Starting);
        assert_eq!(helper.lane_change_direction, 2);

        // Opposing torque cancels the executing maneuver even though the live cue already dropped.
        let mut cancel_frame = middle_lane(60., "none");
        cancel_frame.car.steering_pressed = true;
        cancel_frame.car.steering_torque = 1.0;
        helper
            .update(&cancel_frame, keep, |_| None)
            .expect("valid model");
        assert_eq!(helper.lane_change_state, State::Off);
        assert_eq!(helper.lane_change_direction, 0);
        assert_eq!(helper.desire, 0);
        assert_eq!(helper.atc_active, 2);
        assert!(helper.blinker_ignore);
        assert_eq!(helper.lane_change_ll_prob, 1.0);
        assert!(!helper.atc_lane_change);
    }
}

#[cfg(test)]
mod remote_lane_tests {
    use super::DesireHelper;
    use crate::types::{Config, Input, State};

    const N: usize = 33;

    /// Ego lane ±1.75 m; with `left_lane` a 3.5 m lane opens on the left,
    /// otherwise the road edge sits on the left line (a two-way road).
    fn input(kph: f64, left_lane: bool) -> Input {
        let mut input = Input {
            lateral_active: true,
            ..Input::default()
        };
        input.car.v_ego = kph / 3.6;
        input.car.drive = true;
        input.car.can_valid = true;
        input.car.turn_signal_driver_valid = true;
        let line = |y: f64| vec![y; N];
        input.model.lane_lines = [line(-5.25), line(-1.75), line(1.75), line(5.25)];
        input.model.lane_line_probs = [if left_lane { 0.9 } else { 0.0 }, 0.9, 0.9, 0.0];
        input.model.road_edges = [line(if left_lane { -5.6 } else { -2.0 }), line(5.6)];
        input.model.orientation_rate_z = vec![0.; N];
        input
    }

    /// Settle on `input`, press the remote's laneLeft once, run on.
    /// Returns (reached Starting, any turn desire, lamp request at Starting).
    fn press(input: &Input) -> (bool, bool, Option<(u8, bool)>) {
        let mut helper = DesireHelper::new(true, None);
        for _ in 0..40 {
            helper
                .update(input, Config::default, |_| None)
                .expect("valid model");
        }
        let mut pending = true;
        let (mut started, mut turned, mut lamp) = (false, false, None);
        for _ in 0..20 {
            helper
                .update(input, Config::default, |allowed| {
                    (allowed && std::mem::take(&mut pending)).then(|| "laneLeft".to_owned())
                })
                .expect("valid model");
            turned |= matches!(helper.desire, 1 | 2);
            if helper.lane_change_state == State::Starting && !started {
                started = true;
                lamp = Some((helper.auto_turn_signal, helper.auto_turn_signal_lane_change));
            }
        }
        (started, turned, lamp)
    }

    #[test]
    fn a_remote_lane_change_below_lane_change_speed_starts_into_a_seen_lane() {
        let (started, turned, lamp) = press(&input(20., true));
        assert!(started, "20 km/h, left lane seen");
        assert!(!turned, "never the low-speed turn guess");
        assert_eq!(
            lamp,
            Some((1, true)),
            "left lamp requested as a lane change"
        );
    }

    #[test]
    fn a_remote_lane_change_at_speed_also_requests_its_lamp() {
        let (started, _, lamp) = press(&input(60., true));
        assert!(started);
        assert_eq!(lamp, Some((1, true)));
    }

    #[test]
    fn a_low_speed_remote_request_needs_the_lane_walking_pace_and_a_clear_side() {
        let mut blind = input(20., true);
        blind.car.left_blindspot = true;
        for (case, why) in [
            (input(20., false), "no lane on the left"),
            (input(8., true), "below walking pace"),
            (blind, "blind spot"),
        ] {
            let (started, turned, _) = press(&case);
            assert!(!started, "{why}");
            assert!(!turned, "{why}: no turn desire either");
        }
    }
}

#[cfg(test)]
mod turn_pulse_tests {
    use super::TurnPulse;

    fn state(turn: u8, believed: bool) -> [f64; 8] {
        let mut s = [0.; 8];
        s[if believed { usize::from(turn) } else { 0 }] = 1.;
        s
    }

    /// Frames (20 Hz) on which the model input goes dark.
    fn gaps(
        turn: u8,
        frames: usize,
        believed: impl Fn(usize) -> bool,
        yaw_rate: impl Fn(usize) -> f64,
    ) -> Vec<usize> {
        let mut pulse = TurnPulse::default();
        (0..frames)
            .filter(|&k| {
                pulse.update(turn, &state(turn, believed(k)), yaw_rate(k));
                pulse.gap()
            })
            .collect()
    }

    #[test]
    fn a_turn_the_model_still_believes_is_never_repulsed() {
        assert!(gaps(2, 400, |k| k > 0, |_| 0.).is_empty());
    }

    #[test]
    fn a_forgotten_turn_gets_one_dark_frame_then_waits_a_second() {
        // The 00000071 shape: believed from the first output, dropped at +6.6 s.
        let got = gaps(2, 200, |k| (1..132).contains(&k), |_| 0.);
        assert_eq!(
            got,
            vec![132, 152, 172, 192],
            "first gap when forgotten, then 1 s apart"
        );
    }

    #[test]
    fn the_first_second_never_counts_as_forgotten() {
        // The model output lags the pulse; no gap while it catches up.
        assert!(gaps(1, 19, |_| false, |_| 0.).is_empty());
        assert_eq!(gaps(1, 21, |_| false, |_| 0.), vec![20]);
    }

    #[test]
    fn once_the_car_has_turned_it_is_never_asked_again() {
        // 0.5 rad/s for 2 s: 57° round before the model forgets at 5 s
        let got = gaps(
            1,
            300,
            |k| k < 100,
            |k| if (40..80).contains(&k) { -0.5 } else { 0. },
        );
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_turn_forgotten_half_way_round_is_asked_again() {
        // 0000007a seg 17: wheel 58°, the car 28° round when the model forgot
        let got = gaps(
            1,
            200,
            |k| (1..134).contains(&k),
            |k| if (40..134).contains(&k) { 0.1 } else { 0. },
        );
        assert_eq!(got.first(), Some(&134), "{got:?}");
    }

    #[test]
    fn other_desires_and_a_new_turn_start_over() {
        assert!(
            gaps(3, 300, |_| false, |_| 0.).is_empty(),
            "lane change is not re-pulsed"
        );
        let mut pulse = TurnPulse::default();
        for _ in 0..30 {
            pulse.update(1, &state(1, false), 0.);
        }
        pulse.update(2, &state(2, false), 0.);
        assert!(!pulse.gap(), "a new turn starts its own interval");
    }
}

#[cfg(test)]
mod ev4_city_signal_tests {
    use super::DesireHelper;
    use crate::ev4::{Road, Settings};
    use crate::types::{Config, Input, State};

    const N: usize = 33;

    #[test]
    fn city_waiting_sets_auto_turn_signal_during_pre_lane_change() {
        let mut helper = DesireHelper::new(false, None).with_ev4(true);
        let cfg = || Config {
            ev4: Settings {
                city_signal: Some(true),
                ..Settings::default()
            },
            ..Config::default()
        };
        let line = |y: f64| vec![y; N];
        let mut now = 100.0;
        let make_input = |t: f64, atc: &str, turn_info: i32| {
            let mut input = Input {
                lateral_active: true,
                ..Input::default()
            };
            input.indicator.now = t;
            input.indicator.valid = true;
            input.indicator.assistant_valid = true;
            input.indicator.navigation_valid = true;
            input.car.v_ego = 50.0 / 3.6;
            input.car.right_lane_line = 10;
            input.car.lane_line_info_mono_time = ((t - 0.05) * 1e9) as u64;
            input.navigation.atc_type = atc.into();
            input.navigation.x_turn_info = turn_info;
            input.navigation.x_dist_to_turn = 180.0;
            input.model.lane_lines = [line(-5.25), line(-1.75), line(1.75), line(5.25)];
            input.model.lane_line_probs = [0.0, 0.9, 0.9, 0.9];
            input.model.road_edges = [line(-2.2), line(5.6)];
            input.model.orientation_rate_z = vec![0.0; N];
            input.ev4 = Some(Road {
                stock: true,
                controlled: false,
                city_signal_valid: true,
                radar_valid: true,
                rear_available: true,
                lane: 1,
                count: 2,
                ..Road::default()
            });
            input
        };
        // Settle right lane geometry so PreLaneChange sees lane_change_available_geom.
        for _ in 0..25 {
            now += 0.05;
            helper
                .update(&make_input(now, "", 0), cfg, |_| None)
                .expect("valid model");
        }
        // Trigger right city ATC pre-signal: EV4 enters PreLaneChange then waits on CitySignal receipt.
        for _ in 0..3 {
            now += 0.05;
            helper
                .update(&make_input(now, "atc right", 2), cfg, |_| None)
                .expect("valid model");
        }
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        assert_ne!(helper.ev4.city.request_ns(), 0);
        assert_eq!(helper.auto_turn_signal, 2);
        assert!(helper.auto_turn_signal_lane_change);
        // Next frame keeps the pre-signal lamp while city_waiting persists.
        now += 0.05;
        let mut next = make_input(now, "atc right", 2);
        next.ev4.as_mut().unwrap().city_signal_sent = helper.ev4.city.request_ns();
        helper.update(&next, cfg, |_| None).expect("valid model");
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        assert_eq!(helper.auto_turn_signal, 2);
        assert!(helper.auto_turn_signal_lane_change);
    }
}

#[cfg(test)]
mod atc_lane_line_check_tests {
    use super::DesireHelper;
    use crate::ev4::{Exit, Road};
    use crate::types::{Config, Input, Lead, State};

    const N: usize = 33;

    struct AtcDrive {
        helper: DesireHelper,
        input: Input,
        config: Config,
        now: f64,
        stale_line: bool,
    }

    impl AtcDrive {
        fn new(ev4: bool) -> Self {
            let helper = DesireHelper::new(false, None).with_ev4(ev4);
            let mut input = Input {
                lateral_active: true,
                lane_change_prob: 0.5,
                ..Input::default()
            };
            input.car.can_valid = true;
            input.car.drive = true;
            input.car.driving_gear = true;
            input.car.v_ego = 20.0;
            input.car.left_lane_line = 11;
            input.car.right_lane_line = 21;
            input.model.lane_lines = [-5.4, -1.8, 1.8, 5.4].map(|y| vec![y; N]);
            input.model.road_edges = [-8.0, 8.0].map(|y| vec![y; N]);
            input.model.lane_line_probs = [1.0; 4];
            input.model.orientation_rate_z = vec![0.0; N];
            input.indicator.valid = true;
            input.indicator.assistant_valid = true;
            input.indicator.navigation_valid = ev4;
            input.ev4 = Some(Road {
                rear_available: true,
                radar_valid: true,
                ..Road::default()
            });
            let mut drive = Self {
                helper,
                input,
                config: Config::default(),
                now: 10.0,
                stale_line: false,
            };
            drive.step(30); // Existing adjacent lane: do not arm the last-lane shortcut.
            drive.input.navigation.atc_type = "fork right".into();
            drive.step(3);
            assert_eq!(drive.helper.lane_change_state, State::PreLaneChange);
            assert!(!drive.helper.auto_lane_change_enable);
            drive
        }

        fn step(&mut self, frames: usize) -> State {
            let cfg = self.config.clone();
            for _ in 0..frames {
                self.now += 0.05;
                self.input.indicator.now = self.now;
                let age = if self.stale_line { 1.0 } else { 0.01 };
                self.input.car.lane_line_info_mono_time = ((self.now - age) * 1e9) as u64;
                self.helper
                    .update(&self.input, || cfg.clone(), |_| None)
                    .expect("valid model");
            }
            self.helper.lane_change_state
        }

        fn open_right_lane(&mut self, mode: i32, line: i32) {
            self.open_right_lane_from(mode, 11, line);
        }

        fn open_right_lane_from(&mut self, mode: i32, closed_line: i32, line: i32) {
            self.config.line_check = mode;
            self.helper.config.line_check = mode;
            self.input.car.right_lane_line = closed_line;
            self.input.model.lane_line_probs[3] = 0.0;
            self.input.model.lane_lines[3] = vec![2.8; N];
            self.input.model.road_edges[1] = vec![2.8; N];
            assert_eq!(self.step(30), State::PreLaneChange);
            assert!(self.helper.auto_lane_change_enable);
            self.input.car.right_lane_line = line;
            self.input.model.lane_line_probs[3] = 1.0;
            self.input.model.lane_lines[3] = vec![5.4; N];
            self.input.model.road_edges[1] = vec![8.0; N];
        }

        fn finish_right_atc(&mut self, crossed: bool) {
            assert_eq!(self.helper.lane_change_state, State::Starting);
            if crossed {
                self.input.model.lane_lines[2][0] = 0.3;
                self.step(1);
                self.input.model.lane_lines[2][0] = 2.1;
                self.step(1);
                self.input.model.lane_lines[2][0] = 1.8;
            }
            let prev_prob = self.input.lane_change_prob;
            self.input.lane_change_prob = 0.0;
            for _ in 0..50 {
                if self.step(1) == State::PreLaneChange {
                    break;
                }
            }
            self.input.lane_change_prob = prev_prob;
            assert_eq!(self.helper.lane_change_state, State::PreLaneChange);
            assert!(self.helper.next_lane_change);
            assert_eq!(self.helper.atc_repeat_crossed, crossed);
            assert!(!self.helper.atc_lane_change);
        }
    }

    fn manjong_exits(xd: f64) -> Vec<Exit> {
        [
            (2, 0, -681.0, 154.0),
            (1, 2, -395.0, 0.0),
            (2, 0, -245.0, 129.0),
            (1, 2, -4.0, 0.0),
        ]
        .into_iter()
        .map(|(source, side, rel, length)| Exit {
            source,
            side,
            distance: xd + rel,
            length,
        })
        .collect()
    }

    #[test]
    fn atc_confirms_dashes_without_an_extra_solid_hold() {
        for mode in [0, 1, 2] {
            let mut drive = AtcDrive::new(false);
            drive.config.line_check = mode;
            drive.helper.config.line_check = mode;
            drive.input.car.right_lane_line = 11;
            drive.stale_line = true;
            assert_eq!(drive.step(40), State::PreLaneChange, "mode={mode}");
            drive.stale_line = false;
            for _ in 0..5 {
                // One-frame dashed flicker inside a solid line must not start.
                drive.input.car.right_lane_line = 10;
                drive.step(1);
                drive.input.car.right_lane_line = 11;
                assert_eq!(drive.step(4), State::PreLaneChange, "mode={mode}");
            }
            drive.input.car.right_lane_line = 10;
            assert_eq!(drive.step(4), State::PreLaneChange, "mode={mode}");
            assert_eq!(drive.step(1), State::Starting, "mode={mode}");
            assert!(!drive.input.car.steering_pressed);
        }
    }

    #[test]
    fn atc_new_lane_obeys_lane_line_check() {
        for repeat in [false, true] {
            for mode in [0, 1, 2] {
                for line in [11, 14, 2, 21] {
                    let mut drive = AtcDrive::new(false);
                    if repeat {
                        drive.input.car.right_lane_line = 10;
                        assert_eq!(drive.step(10), State::Starting);
                        drive.finish_right_atc(true);
                    }
                    drive.open_right_lane(mode, line);
                    let allowed = mode == 0 && line != 21;
                    assert_eq!(
                        drive.step(10),
                        if allowed {
                            State::Starting
                        } else {
                            State::PreLaneChange
                        },
                        "repeat={repeat}, mode={mode}, line={line}"
                    );
                    assert!(drive.helper.right.lane_available_trigger);
                    assert!(!drive.input.car.steering_pressed);
                    assert_eq!(
                        drive.helper.atc_lane_change, allowed,
                        "repeat={repeat}, mode={mode}, line={line}"
                    );
                }
            }
        }
    }

    #[test]
    fn new_lane_repeat_needs_crossing() {
        let mut drive = AtcDrive::new(false);
        drive.open_right_lane(0, 11);
        assert_eq!(drive.step(10), State::Starting);
        drive.finish_right_atc(false);
        drive.open_right_lane(0, 11);
        assert_eq!(drive.step(15), State::PreLaneChange);
        assert!(drive.helper.right.lane_available_trigger);
    }

    #[test]
    fn repeat_cannot_reuse_previous_opening() {
        let mut drive = AtcDrive::new(false);
        drive.open_right_lane(0, 11);
        drive.input.model.road_edges[1] = vec![5.6; N];
        assert_eq!(drive.step(10), State::Starting);
        drive.finish_right_atc(true);
        assert!(drive.helper.right.lane_appeared);
        assert_eq!(drive.step(20), State::PreLaneChange);
        drive.open_right_lane(0, 11);
        assert_eq!(drive.step(10), State::Starting);
    }

    #[test]
    fn repeat_cannot_reuse_previous_opening_with_stock_navi_last_lane() {
        let mut drive = AtcDrive::new(true);
        drive.input.ev4.as_mut().unwrap().controlled = true;
        drive.open_right_lane_from(0, 14, 14);
        drive.input.model.road_edges[1] = vec![5.6; N];
        assert_eq!(drive.step(10), State::Starting);
        {
            let r = drive.input.ev4.as_mut().unwrap();
            r.lane = 3;
            r.count = 3;
        }
        drive.finish_right_atc(true);
        assert!(drive.helper.right.lane_appeared);
        assert_eq!(drive.step(20), State::PreLaneChange);
        assert!(!drive.helper.auto_lane_change_enable);
        drive.open_right_lane_from(0, 14, 14);
        assert_eq!(drive.step(10), State::Starting);
    }

    #[test]
    fn repeat_opening_keeps_dashed_confirmation() {
        let mut drive = AtcDrive::new(false);
        drive.open_right_lane(0, 11);
        assert_eq!(drive.step(10), State::Starting);
        drive.finish_right_atc(true);
        drive.open_right_lane(1, 10);
        assert_eq!(drive.step(11), State::PreLaneChange);
        assert_eq!(drive.step(1), State::Starting);
    }

    #[test]
    fn atc_new_lane_still_requires_clear_inputs() {
        for repeat in [false, true] {
            for block in [
                "stale_line",
                "rear",
                "rear_missing",
                "bsd",
                "bsd_raw",
                "radar",
                "inputs",
                "front_gap",
                "earlier_exit",
                "torque_setting",
                "gear",
                "steer_fault",
                "can",
            ] {
                let ev4 = block == "earlier_exit";
                let mut drive = AtcDrive::new(ev4);
                if ev4 {
                    let r = drive.input.ev4.as_mut().unwrap();
                    r.controlled = true;
                    r.lane = 2;
                    r.count = 3;
                    drive.input.navigation.x_dist_to_turn = 528.0;
                }
                if repeat {
                    drive.input.car.right_lane_line = 10;
                    // EV4 retains the 1 s solid_until hold from the fixture's initial yellow line.
                    assert_eq!(
                        drive.step(if ev4 { 25 } else { 10 }),
                        State::Starting,
                        "block={block}"
                    );
                    drive.finish_right_atc(true);
                }
                if ev4 {
                    drive.open_right_lane_from(0, 14, 14);
                    drive.input.ev4.as_mut().unwrap().exits = manjong_exits(528.0);
                } else {
                    drive.open_right_lane(0, 11);
                }
                drive.stale_line = block == "stale_line";
                if let Some(r) = drive.input.ev4.as_mut() {
                    r.rear_block[1] = block == "rear";
                    r.rear_available = block != "rear_missing";
                    r.oem_blind[1] = block == "bsd";
                    r.radar_valid = block != "radar";
                }
                drive.input.car.right_blindspot = block == "bsd_raw";
                drive.input.indicator.valid = block != "inputs";
                if block == "front_gap" {
                    drive.input.objects[1].push(Lead {
                        status: true,
                        d_rel: 32.0,
                        v_rel: Some(-10.0),
                        v_lead: Some(10.0),
                        radar_track_id: -1,
                    });
                } else if block == "torque_setting" {
                    drive.config.need_torque = 1;
                    drive.helper.config.need_torque = 1;
                } else if block == "gear" {
                    drive.input.car.drive = false;
                } else if block == "steer_fault" {
                    drive.input.car.steer_fault_temporary = true;
                } else if block == "can" {
                    drive.input.car.can_valid = false;
                }
                assert_eq!(
                    drive.step(15),
                    State::PreLaneChange,
                    "repeat={repeat}, block={block}"
                );
            }
        }
    }

    #[test]
    fn atc_solid_line_torque_override_requires_mode_two() {
        for mode in [1, 2] {
            let mut drive = AtcDrive::new(false);
            drive.open_right_lane(mode, 11);
            assert_eq!(drive.step(10), State::PreLaneChange, "mode={mode}");
            drive.input.car.steering_pressed = true;
            drive.input.car.steering_torque = -1.0;
            assert_eq!(
                drive.step(2),
                if mode == 2 {
                    State::Starting
                } else {
                    State::PreLaneChange
                },
                "mode={mode}"
            );
        }
    }

    #[test]
    fn raw_zero_geometry_path_starts_without_oem_line_metadata() {
        let mut helper = DesireHelper::new(false, None);
        let mut input = Input {
            lateral_active: true,
            lane_change_prob: 0.5,
            ..Input::default()
        };
        input.car.v_ego = 20.0;
        input.car.right_lane_line = 0;
        input.navigation.atc_type = "fork right".into();
        input.model.lane_lines = [-5.4, -1.8, 1.8, 2.8].map(|y| vec![y; N]);
        input.model.road_edges = [-8.0, 2.8].map(|y| vec![y; N]);
        input.model.lane_line_probs = [1.0, 1.0, 1.0, 0.0];
        input.model.orientation_rate_z = vec![0.0; N];
        for _ in 0..30 {
            helper
                .update(&input, Config::default, |_| None)
                .expect("valid model");
        }
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        assert!(helper.auto_lane_change_enable);
        input.model.lane_line_probs[3] = 1.0;
        input.model.lane_lines[3] = vec![5.4; N];
        input.model.road_edges[1] = vec![8.0; N];
        for _ in 0..10 {
            helper
                .update(&input, Config::default, |_| None)
                .expect("valid model");
        }
        assert_eq!(helper.lane_change_state, State::Starting);
    }

    #[test]
    fn ev4_opening_obeys_lane_line_check_and_retains_solid_hold() {
        for (mode, closed_line, open_line, expected) in [
            (0, 14, 14, State::Starting),
            (0, 14, 21, State::PreLaneChange),
            (0, 11, 11, State::PreLaneChange), // EV4 keeps the 1 s solid_until hold
            (1, 14, 14, State::PreLaneChange),
            (2, 14, 14, State::PreLaneChange),
        ] {
            let mut drive = AtcDrive::new(true);
            drive.input.ev4.as_mut().unwrap().controlled = true;
            drive.open_right_lane_from(mode, closed_line, open_line);
            assert_eq!(
                drive.step(10),
                expected,
                "mode={mode}, closed={closed_line}, open={open_line}"
            );
        }
    }

    #[test]
    fn ev4_repeat_opening_obeys_lane_line_check_and_solid_hold() {
        for (mode, closed_line, open_line, expected) in [
            (0, 14, 14, State::Starting),
            (0, 14, 21, State::PreLaneChange),
            (0, 11, 11, State::PreLaneChange), // EV4 keeps the 1 s solid_until hold
            (1, 14, 14, State::PreLaneChange),
            (2, 14, 14, State::PreLaneChange),
            (1, 11, 10, State::PreLaneChange), // EV4 dashed repeat keeps solid_until hold
        ] {
            let mut drive = AtcDrive::new(true);
            drive.input.ev4.as_mut().unwrap().controlled = true;
            drive.open_right_lane_from(0, 14, 14);
            assert_eq!(drive.step(10), State::Starting);
            drive.finish_right_atc(true);
            drive.open_right_lane_from(mode, closed_line, open_line);
            assert_eq!(
                drive.step(10),
                expected,
                "mode={mode}, closed={closed_line}, open={open_line}"
            );
            assert_eq!(
                drive.helper.atc_dashed_count, 0,
                "mode={mode}, closed={closed_line}, open={open_line}"
            );
            assert_eq!(
                drive.helper.atc_lane_change,
                expected == State::Starting,
                "mode={mode}, closed={closed_line}, open={open_line}"
            );
        }
    }

    #[test]
    fn non_ev4_city_dashed_hold_gates_repeat_opening_and_stabilizes_at_0_3s() {
        let mut drive = AtcDrive::new(false);
        drive.config.ev4.pre_lane = true;
        drive.config.ev4.city_pre_lane_distance = 400;
        drive.helper.config.ev4 = drive.config.ev4.clone();
        drive.input.ev4.as_mut().unwrap().controlled = false;
        drive.input.car.right_lane_line = 10;
        drive.step(1);
        assert!(!drive.helper.ev4.city_line_ready(drive.now, 2));
        drive.step(4);
        assert!(!drive.helper.ev4.city_line_ready(drive.now, 2));
        drive.step(3);
        assert!(drive.helper.ev4.city_line_ready(drive.now, 2));

        // Repeat opening under city_atc_auto is blocked when line is not 10/15 for 0.3 s.
        let mut drive = AtcDrive::new(false);
        drive.config.ev4.pre_lane = true;
        drive.config.ev4.city_pre_lane_distance = 400;
        drive.helper.config.ev4 = drive.config.ev4.clone();
        drive.input.ev4.as_mut().unwrap().controlled = false;
        drive.input.car.right_lane_line = 10;
        assert_eq!(drive.step(10), State::Starting);
        drive.finish_right_atc(true);
        drive.open_right_lane(0, 12);
        assert_eq!(drive.step(10), State::PreLaneChange);
    }

    #[test]
    fn ev4_non_highway_line_12_opening_obeys_lane_line_check_and_solid_hold() {
        for (mode, closed_line, open_line, expected) in [
            (0, 12, 12, State::Starting),
            (1, 12, 12, State::PreLaneChange),
            (0, 11, 12, State::PreLaneChange), // EV4 solid_until hold still applies
            (0, 14, 14, State::PreLaneChange), // non-highway line 14 stays blocked
        ] {
            let mut drive = AtcDrive::new(true);
            drive.input.ev4.as_mut().unwrap().controlled = false;
            drive.open_right_lane_from(mode, closed_line, open_line);
            assert_eq!(
                drive.step(10),
                expected,
                "mode={mode}, closed={closed_line}, open={open_line}"
            );
        }
    }
}

#[cfg(test)]
mod non_ev4_auto_lane_tests {
    use super::{target_front_clear, DesireHelper};
    use crate::ev4::{Road, Settings, Track};
    use crate::types::{Config, Input, State};

    const N: usize = 33;

    fn highway_input() -> Input {
        let mut input = Input {
            lateral_active: true,
            lane_change_prob: 0.01,
            ..Input::default()
        };
        input.car.can_valid = true;
        input.car.drive = true;
        input.car.driving_gear = true;
        input.car.v_ego = 29.0;
        input.car.left_lane_line = 0;
        input.car.right_lane_line = 0;
        input.model.lane_lines = [-5.4, -1.8, 1.8, 5.4].map(|y| vec![y; N]);
        input.model.road_edges = [-8.0, 8.0].map(|y| vec![y; N]);
        input.model.lane_line_probs = [1.0; 4];
        input.model.orientation_rate_z = vec![0.0; N];
        input.indicator.valid = true;
        input.indicator.assistant_valid = true;
        input.indicator.navigation_valid = true;
        input.ev4 = Some(Road {
            controlled: true,
            cruise: true,
            set_speed: 31.0,
            lane: 2,
            count: 4,
            radar_valid: true,
            rear_available: false,
            ..Road::default()
        });
        input
    }

    fn base_config() -> Config {
        Config {
            delay_tenths: 20.0,
            ev4: Settings {
                pass: true,
                return_after_pass: true,
                min_speed: 60,
                drop: 10,
                max_drop: 0,
                fast_diff: 20,
                slow_time: 3,
                cooldown: 15,
                keep_right_time: 0,
                ..Settings::default()
            },
            ..Config::default()
        }
    }

    #[test]
    fn fast_preemptive_overtake_bypasses_delay_while_slow_overtake_waits() {
        // Fast pre-emptive overtake bypasses 2.0 s lane_change_delay.
        let mut helper = DesireHelper::new(false, None);
        let cfg = base_config();
        helper.config = cfg.clone();
        let mut input = highway_input();
        for _ in 0..25 {
            input.indicator.now += 0.05;
            helper.update(&input, || cfg.clone(), |_| None).unwrap();
        }
        {
            let r = input.ev4.as_mut().unwrap();
            r.lead = true;
            r.radar = true;
            r.id = 42;
            r.distance = 60.0;
            r.speed = 20.0;
            r.accel = 0.0;
        }
        let mut entered_pre = false;
        for _ in 0..20 {
            input.indicator.now += 0.05;
            helper.update(&input, || cfg.clone(), |_| None).unwrap();
            if helper.lane_change_state == State::PreLaneChange {
                entered_pre = true;
                break;
            }
        }
        assert!(entered_pre);
        assert!(helper.lane_change_delay > 1.5);
        assert!(helper.ev4.fast_triggered());

        // Very next frame must enter Starting despite lane_change_delay > 0.
        input.indicator.now += 0.05;
        helper.update(&input, || cfg.clone(), |_| None).unwrap();
        assert_eq!(helper.lane_change_state, State::Starting);
        assert_eq!(helper.auto_overtake_direction, 1);

        // Slow overtake must wait out the full 2.0 s lane_change_delay.
        let mut slow_helper = DesireHelper::new(false, None);
        slow_helper.config = cfg.clone();
        let mut slow_input = highway_input();
        slow_input.car.v_ego = 18.0;
        for _ in 0..25 {
            slow_input.indicator.now += 0.05;
            slow_helper
                .update(&slow_input, || cfg.clone(), |_| None)
                .unwrap();
        }
        {
            let r = slow_input.ev4.as_mut().unwrap();
            r.lead = true;
            r.radar = false;
            r.speed = 18.0;
            r.distance = 40.0;
        }
        let mut slow_pre = false;
        for _ in 0..65 {
            slow_input.indicator.now += 0.05;
            slow_helper
                .update(&slow_input, || cfg.clone(), |_| None)
                .unwrap();
            if slow_helper.lane_change_state == State::PreLaneChange {
                slow_pre = true;
                break;
            }
        }
        assert!(slow_pre);
        assert!(!slow_helper.ev4.fast_triggered());
        for _ in 0..39 {
            slow_input.indicator.now += 0.05;
            slow_helper
                .update(&slow_input, || cfg.clone(), |_| None)
                .unwrap();
            assert_eq!(slow_helper.lane_change_state, State::PreLaneChange);
        }
        slow_input.indicator.now += 0.05;
        slow_helper
            .update(&slow_input, || cfg.clone(), |_| None)
            .unwrap();
        assert_eq!(slow_helper.lane_change_state, State::Starting);
        assert_eq!(slow_helper.auto_overtake_direction, 1);
    }

    #[test]
    fn non_ev4_overtake_survives_lamp_echo_returns_right_and_keep_right_latches() {
        let mut helper = DesireHelper::new(false, None);
        let mut cfg = base_config();
        cfg.delay_tenths = 0.0;
        helper.config = cfg.clone();
        let mut input = highway_input();
        for _ in 0..25 {
            input.indicator.now += 0.05;
            helper.update(&input, || cfg.clone(), |_| None).unwrap();
        }
        {
            let r = input.ev4.as_mut().unwrap();
            r.lead = true;
            r.radar = true;
            r.id = 55;
            r.distance = 55.0;
            r.speed = 20.0;
            r.accel = 0.0;
        }
        for _ in 0..20 {
            input.indicator.now += 0.05;
            helper.update(&input, || cfg.clone(), |_| None).unwrap();
            if helper.lane_change_state == State::Starting {
                break;
            }
        }
        assert_eq!(helper.lane_change_state, State::Starting);
        assert_eq!(helper.auto_overtake_direction, 1);

        // Echo left blinker lamp during Starting and Finishing (no stalk press):
        // must NOT cancel overtake and must arm return_pending once moved to lane 1.
        input.car.left_blinker = true;
        input.ev4.as_mut().unwrap().lane = 1;
        let mut finished = false;
        for _ in 0..40 {
            input.indicator.now += 0.05;
            helper.update(&input, || cfg.clone(), |_| None).unwrap();
            if matches!(helper.lane_change_state, State::Off | State::PreLaneChange) {
                finished = true;
                break;
            }
        }
        assert!(finished);
        assert_eq!(helper.auto_overtake_direction, 0);

        // Lamp turns off; wait 5 s + 3 s clear for automatic right return.
        input.car.left_blinker = false;
        input.ev4.as_mut().unwrap().lead = false;
        let mut returning = false;
        for _ in 0..120 {
            input.indicator.now += 0.05;
            helper.update(&input, || cfg.clone(), |_| None).unwrap();
            if helper.lane_change_state == State::Starting {
                returning = true;
                break;
            }
        }
        assert!(returning);
        assert_eq!(helper.lane_change_direction, 2);
        assert_eq!(helper.auto_overtake_direction, 2);

        // Countersteer against executing right return cancels back to Off immediately.
        input.car.steering_pressed = true;
        input.car.steering_torque = 2.0;
        input.indicator.now += 0.05;
        helper.update(&input, || cfg.clone(), |_| None).unwrap();
        assert_eq!(helper.lane_change_state, State::Off);
        assert_eq!(helper.auto_overtake_direction, 0);

        // Non-EV4 KeepRight latches keep_right_lane_change at Starting.
        let mut kr_helper = DesireHelper::new(false, None);
        let mut kr_cfg = base_config();
        kr_cfg.delay_tenths = 0.0;
        kr_cfg.ev4.pass = false;
        kr_cfg.ev4.keep_right_time = 2;
        kr_helper.config = kr_cfg.clone();
        let mut kr_input = highway_input();
        kr_input.ev4.as_mut().unwrap().lane = 1;
        let mut kr_started = false;
        for _ in 0..140 {
            kr_input.indicator.now += 0.05;
            kr_helper
                .update(&kr_input, || kr_cfg.clone(), |_| None)
                .unwrap();
            if kr_helper.lane_change_state == State::Starting {
                kr_started = true;
                break;
            }
        }
        assert!(kr_started);
        assert_eq!(kr_helper.lane_change_direction, 2);
        assert!(kr_helper.keep_right_lane_change);
        assert_eq!(kr_helper.auto_overtake_direction, 0);
    }

    #[test]
    fn non_ev4_target_front_clear_ignores_cut_in_and_rear_far_blocks_side() {
        let mut input = highway_input();
        // Cut-in track at 2 m is excluded from ATC target_front_clear; normal track at 2 m blocks.
        input.ev4.as_mut().unwrap().tracks[1].push(Track {
            distance: 2.0,
            relative: -2.0,
            path: -3.0,
            y: -3.0,
            radar: true,
            radar_track_id: 10,
            cut_in: true,
        });
        assert!(target_front_clear(&input, 1));
        input.ev4.as_mut().unwrap().tracks[1][0].cut_in = false;
        assert!(!target_front_clear(&input, 1));

        // Corner radar far-rear detection blocks side availability on non-EV4 too.
        let mut helper = DesireHelper::new(false, None);
        let mut side_input = highway_input();
        for _ in 0..25 {
            side_input.indicator.now += 0.05;
            helper
                .update(&side_input, Config::default, |_| None)
                .unwrap();
        }
        assert!(helper.right.lane_change_available);
        side_input.ev4.as_mut().unwrap().rear[1] = 25.0;
        side_input.indicator.now += 0.05;
        helper
            .update(&side_input, Config::default, |_| None)
            .unwrap();
        assert!(helper.right.rear.far_blocked());
        assert!(!helper.right.lane_change_available);
    }
}

#[cfg(test)]
mod domain3_parity_tests {
    use super::DesireHelper;
    use crate::ev4::{route::Guidance, Road, Settings};
    use crate::types::{Config, IndicatorConfig, Input, State, DT};

    const N: usize = 33;

    fn open_road_input(now: f64) -> Input {
        let mut input = Input {
            lateral_active: true,
            lane_change_prob: 0.5,
            ..Input::default()
        };
        input.indicator.now = now;
        input.indicator.valid = true;
        input.indicator.assistant_valid = true;
        input.indicator.navigation_valid = true;
        input.car.can_valid = true;
        input.car.drive = true;
        input.car.driving_gear = true;
        input.car.v_ego = 20.0;
        input.car.left_lane_line = 10;
        input.car.right_lane_line = 10;
        input.car.lane_line_info_mono_time = ((now - 0.02) * 1e9) as u64;
        input.model.lane_lines = [-5.4, -1.8, 1.8, 5.4].map(|y| vec![y; N]);
        input.model.road_edges = [-8.0, 8.0].map(|y| vec![y; N]);
        input.model.lane_line_probs = [1.0; 4];
        input.model.orientation_rate_z = vec![0.0; N];
        input.ev4 = Some(Road {
            radar_valid: true,
            rear_available: true,
            cruise: true,
            ..Road::default()
        });
        input
    }

    #[test]
    fn non_ev4_kick_model_owns_lamp_and_drives_tbt_turn_blinker() {
        let mut helper = DesireHelper::new(true, None).with_kick(true);
        let cfg = || Config {
            ev4: Settings {
                kick_model: true,
                ..Settings::default()
            },
            ..Config::default()
        };
        // Advance past frame 100 so kick_model loads just like DesireHelper._update_params_periodic.
        let mut now = 10.0;
        for _ in 0..100 {
            now += DT;
            let input = open_road_input(now);
            helper.update(&input, cfg, |_| None).unwrap();
        }
        assert!(helper.config.ev4.kick_model);

        // Non-EV4 TBT turn blinker lights and owns the lamp even with ev4 == None.
        now += DT;
        let mut turn_input = open_road_input(now);
        turn_input.ev4 = None;
        turn_input.navigation.atc_type = "turn right".into();
        turn_input.navigation.x_turn_info = 2;
        turn_input.navigation.x_dist_to_turn = 30.0;
        helper.update(&turn_input, cfg, |_| None).unwrap();
        assert_eq!(helper.auto_turn_signal, 2);
        assert!(!helper.auto_turn_signal_lane_change);
        assert_ne!(helper.boundary_indicator.blocked & 2, 0);

        // Non-EV4 lane-change start owns the kicked lamp via boundary_indicator.own.
        let mut lc_helper = DesireHelper::new(true, None).with_kick(true);
        lc_helper.frame = 99;
        now = 20.0;
        for _ in 0..25 {
            now += DT;
            let input = open_road_input(now);
            lc_helper.update(&input, cfg, |_| None).unwrap();
        }
        for _ in 0..10 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "fork right".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 150.0;
            lc_helper.update(&input, cfg, |_| None).unwrap();
            if lc_helper.lane_change_state == State::Starting {
                break;
            }
        }
        assert_eq!(lc_helper.lane_change_state, State::Starting);
        assert_ne!(lc_helper.boundary_indicator.blocked & 2, 0);
    }

    #[test]
    fn non_ev4_kick_city_lane_signal_gates_lane_change_via_physical_hold_feedback() {
        let mut helper = DesireHelper::new(true, None).with_kick(true);
        let cfg = || Config {
            ev4: Settings {
                city_signal: Some(true),
                ..Settings::default()
            },
            ..Config::default()
        };
        let mut now = 50.0;
        for _ in 0..25 {
            now += DT;
            let mut input = open_road_input(now);
            input.indicator.config = Some(IndicatorConfig {
                kick: true,
                auto_blinker_mode2: true,
                city_signal: Some(true),
                ..IndicatorConfig::default()
            });
            helper.update(&input, cfg, |_| None).unwrap();
        }
        // Trigger non-EV4 city ATC right with stock nav on city road (controlled=false).
        for _ in 0..3 {
            now += DT;
            let mut input = open_road_input(now);
            input.car.turn_signal_driver_valid = true;
            input.car.turn_signal_driver_direction = 0;
            input.navigation.atc_type = "atc right".into();
            input.navigation.x_turn_info = 2;
            input.navigation.x_dist_to_turn = 180.0;
            if let Some(r) = input.ev4.as_mut() {
                r.stock = true;
                r.controlled = false;
                r.lane = 1;
                r.count = 2;
            }
            helper.update(&input, cfg, |_| None).unwrap();
        }
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        let req = helper.city_lane_signal_request_ns;
        assert_ne!(req, 0);
        assert_eq!(helper.auto_turn_signal, 2);

        // Feed physical-hold.json receipt + real blinker_lamp until 2s and 30m travel pass.
        let mut started = false;
        for _ in 0..60 {
            now += DT;
            let mut input = open_road_input(now);
            input.car.turn_signal_driver_valid = true;
            input.car.turn_signal_driver_direction = 0;
            input.car.blinker_lamp = 2;
            input.indicator.feedback = Some(serde_json::json!({
                "stamp": now - 0.01,
                "mode": 2,
                "city_lane_signal": {
                    "request": req,
                    "direction": "right",
                    "id": "kick-city-1",
                }
            }));
            input.navigation.atc_type = "atc right".into();
            input.navigation.x_turn_info = 2;
            input.navigation.x_dist_to_turn = 180.0;
            if let Some(r) = input.ev4.as_mut() {
                r.stock = true;
                r.controlled = false;
                r.lane = 1;
                r.count = 2;
            }
            helper.update(&input, cfg, |_| None).unwrap();
            if helper.lane_change_state == State::Starting {
                started = true;
                break;
            }
        }
        assert!(started);
    }

    #[test]
    fn centerline_return_guard_triggers_after_delay_respects_cooldown_and_disable() {
        let mut helper = DesireHelper::new(false, None);
        let mut now = 10.0;
        let make = |t: f64| {
            let mut input = open_road_input(t);
            input.car.left_lane_line = 11;
            input.car.right_lane_line = 21; // yellow line on right -> wrong-way
            input
        };
        // Settle geometry for 10 frames without yellow first, then 29 frames with yellow (< 1.5 s).
        for _ in 0..10 {
            now += DT;
            let input = open_road_input(now);
            helper.update(&input, Config::default, |_| None).unwrap();
        }
        for _ in 0..29 {
            now += DT;
            helper.update(&make(now), Config::default, |_| None).unwrap();
            assert!(!helper.centerline_return_active);
        }
        // Frame 30 reaches 1.5 s: triggers right return pulse and 10 s cooldown.
        now += DT;
        helper.update(&make(now), Config::default, |_| None).unwrap();
        assert!(helper.centerline_return_active);
        assert_eq!(helper.carrot_blinker_state, 2);
        assert_eq!(helper.lane_change_state, State::PreLaneChange);

        // Disabled setting must never trigger.
        let mut off_helper = DesireHelper::new(false, None);
        let off_cfg = || Config {
            ev4: Settings {
                centerline_return_guard: false,
                ..Settings::default()
            },
            ..Config::default()
        };
        let mut t2 = 10.0;
        for _ in 0..45 {
            t2 += DT;
            off_helper.update(&make(t2), off_cfg, |_| None).unwrap();
        }
        assert!(!off_helper.centerline_return_active);
        assert_eq!(off_helper.lane_change_state, State::Off);
    }

    #[test]
    fn fork_cancel_uses_live_commanded_lamps_bitmask() {
        let mut helper = DesireHelper::new(false, None).with_ev4(true);
        let mut now = 10.0;
        // Establish fork right + driver countersteer opposition to arm ForkCancel veto=2.
        let mut input = open_road_input(now);
        input.navigation.atc_type = "fork right canceled".into();
        input.navigation.x_turn_info = 4;
        input.navigation.x_dist_to_turn = 200.0;
        input.car.steering_pressed = true;
        input.car.steering_torque = 5.0;
        helper.update(&input, Config::default, |_| None).unwrap();

        // Dark gap >= 0.5 s releases the veto once a fresh non-commanded lamp appears.
        // Keep atc_type = "none" with x_turn_info = 4 so ATC stays idle while ForkCancel tracks fork=2.
        for _ in 0..12 {
            now += DT;
            let mut dark = open_road_input(now);
            dark.navigation.atc_type = "none".into();
            dark.navigation.x_turn_info = 4;
            dark.navigation.x_dist_to_turn = 180.0;
            helper.update(&dark, Config::default, |_| None).unwrap();
        }
        // Lamp returns while carControl is actively commanding right blinker (commanded_lamps=2):
        // must STAY masked (driver == 0) even though helper.auto_turn_signal == 0.
        now += DT;
        let mut echoed = open_road_input(now);
        echoed.navigation.atc_type = "none".into();
        echoed.navigation.x_turn_info = 4;
        echoed.navigation.x_dist_to_turn = 175.0;
        echoed.car.right_blinker = true;
        echoed.indicator.commanded_lamps = 2;
        assert_eq!(helper.auto_turn_signal, 0);
        helper.update(&echoed, Config::default, |_| None).unwrap();
        assert_eq!(helper.driver_blinker_state, 2);
        assert_eq!(helper.lane_change_state, State::Off);

        // Once commanded_lamps drops to 0 and lamp goes dark then fresh right_blinker lights,
        // ForkCancel releases and accepts the driver's right blinker.
        now += DT;
        let mut clear = open_road_input(now);
        clear.navigation.atc_type = "none".into();
        clear.navigation.x_turn_info = 4;
        clear.navigation.x_dist_to_turn = 170.0;
        helper.update(&clear, Config::default, |_| None).unwrap();

        now += DT;
        let mut fresh = open_road_input(now);
        fresh.navigation.atc_type = "none".into();
        fresh.navigation.x_turn_info = 4;
        fresh.navigation.x_dist_to_turn = 165.0;
        fresh.car.right_blinker = true;
        fresh.indicator.commanded_lamps = 0;
        helper.update(&fresh, Config::default, |_| None).unwrap();
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
    }

    #[test]
    fn city_pre_lane_direction_starts_lane_change_and_sets_atc_lane_change() {
        let mut helper = DesireHelper::new(false, None);
        let cfg = || Config {
            ev4: Settings {
                pre_lane: true,
                city_pre_lane_distance: 400,
                ..Settings::default()
            },
            ..Config::default()
        };
        let mut now = 10.0;
        for _ in 0..25 {
            now += DT;
            let input = open_road_input(now);
            helper.update(&input, cfg, |_| None).unwrap();
        }
        let mut started = false;
        for _ in 0..12 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "turn right prepare".into();
            input.navigation.x_turn_info = 2;
            input.navigation.x_dist_to_turn = 250.0;
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = false;
                r.lane = 1;
                r.count = 3;
            }
            helper.update(&input, cfg, |_| None).unwrap();
            if helper.lane_change_state == State::Starting {
                started = true;
                break;
            }
        }
        assert!(started);
        assert!(helper.atc_lane_change);
        assert_eq!(helper.auto_turn_signal, 2);
        assert!(helper.auto_turn_signal_lane_change);
        assert_eq!(helper.ev4.city_pre_lane_start, 1);
    }

    #[test]
    fn freeway_pre_lane_sets_atc_lane_change_audio_flag() {
        let mut helper = DesireHelper::new(false, None).with_ev4(true);
        let cfg = || Config {
            ev4: Settings {
                pre_lane: true,
                pre_lane_distance: 2000,
                ..Settings::default()
            },
            ..Config::default()
        };
        let mut now = 10.0;
        for _ in 0..25 {
            now += DT;
            let mut input = open_road_input(now);
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 1;
                r.count = 3;
            }
            helper.update(&input, cfg, |_| None).unwrap();
        }
        let mut started = false;
        for _ in 0..15 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "fork right prepare".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 1200.0;
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 1;
                r.count = 3;
            }
            helper.update(&input, cfg, |_| None).unwrap();
            if helper.lane_change_state == State::Starting {
                started = true;
                break;
            }
        }
        assert!(started);
        assert!(helper.atc_lane_change);
    }

    #[test]
    fn vetoed_pulse_frames_flags_conflict_without_latching_atc_active() {
        let mut helper = DesireHelper::new(false, None).with_ev4(true);
        helper.carrot_lane_change_count = 10;
        helper.carrot_blinker_state = 1;
        helper.lane_change_state = State::PreLaneChange;
        helper.lane_change_direction = 1;
        let mut now = 10.0;
        let mut input = open_road_input(now);
        // Countersteer cancels the queued left pulse -> saves vetoed_pulse_side=1, frames>0.
        input.car.steering_pressed = true;
        input.car.steering_torque = -5.0;
        helper.update(&input, Config::default, |_| None).unwrap();
        assert_eq!(helper.vetoed_pulse_side, 1);
        assert!(helper.vetoed_pulse_frames > 0);

        // Next frame: right guidance appears alongside a right lamp echo (no lever).
        // Must flag lamp_conflict=2 / unverified_lamp=2 without latching atc_active=2.
        now += DT;
        let mut next = open_road_input(now);
        next.car.right_blinker = true;
        next.navigation.atc_type = "fork right".into();
        next.navigation.x_turn_info = 4;
        next.navigation.x_dist_to_turn = 300.0;
        helper.update(&next, Config::default, |_| None).unwrap();
        assert_eq!(helper.ev4.lamp_conflict, 2);
        assert_eq!(helper.ev4.unverified_lamp, 2);
        assert_ne!(helper.atc_active, 2);
    }

    #[test]
    fn non_ev4_hold_route_lane_suppresses_automatic_atc_start() {
        let mut helper = DesireHelper::new(false, None);
        let mut now = 10.0;
        for _ in 0..25 {
            now += DT;
            let input = open_road_input(now);
            helper.update(&input, Config::default, |_| None).unwrap();
        }
        for _ in 0..12 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "fork right".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 150.0;
            if let Some(r) = input.ev4.as_mut() {
                r.stock = false;
                r.lane = 2;
                r.count = 3;
                r.guidance = Guidance {
                    external: true,
                    suggested: 2, // lane 2 is already recommended -> hold
                    lanes: 3,
                    ..Default::default()
                };
            }
            helper.update(&input, Config::default, |_| None).unwrap();
            assert_ne!(helper.lane_change_state, State::Starting);
        }
    }

    #[test]
    fn ev4_isolated_right_fork_ramp_ready_starts_before_parallel_lane() {
        let mut helper = DesireHelper::new(false, None).with_ev4(true);
        let mut now = 10.0;
        let base = |t: f64, edges: Vec<f64>| {
            let mut input = open_road_input(t);
            input.car.right_lane_line = 12; // white undecided
            input.navigation.atc_type = "fork right".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 24.0;
            input.model.lane_line_probs = [0.0, 0.9, 0.5, 0.0];
            input.model.road_edge_stds = [0.3, 0.4];
            input.model.road_edges[1] = edges;
            input.ev4 = Some(Road {
                stock: true,
                controlled: true,
                controlled_access_or_motorway: false,
                isolated_right_fork: true,
                road_limit_speed: 50,
                cruise: true,
                is_exit: true,
                junction_side: 2,
                junction_distance: 24.0,
                radar_valid: true,
                rear_available: true,
                ..Road::default()
            });
            input
        };
        // Settle last-lane state on narrow shoulder (edge at 3.8 m, line at 1.8 m -> dist 2.0 m).
        for _ in 0..25 {
            now += DT;
            helper
                .update(&base(now, vec![3.8; N]), Config::default, |_| None)
                .unwrap();
        }
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        assert!(helper.auto_lane_change_enable);

        // Diverge opens ahead for 5 frames while 1 s probe stays narrow, then clears at 1 s probe.
        let mut opening = vec![3.8; 11];
        opening.extend([4.1, 4.3, 4.5, 4.6, 4.7]);
        opening.extend(std::iter::repeat_n(4.9, 17));
        for _ in 0..5 {
            now += DT;
            helper
                .update(&base(now, opening.clone()), Config::default, |_| None)
                .unwrap();
        }
        assert_eq!(helper.lane_change_state, State::PreLaneChange);

        let mut wide = vec![4.1; 9];
        wide.extend([4.25, 4.45, 4.55, 4.65, 4.75, 4.85, 4.95]);
        wide.extend(std::iter::repeat_n(5.05, 17));
        now += DT;
        helper
            .update(&base(now, wide.clone()), Config::default, |_| None)
            .unwrap();
        assert_eq!(helper.lane_change_state, State::PreLaneChange);
        now += DT;
        helper
            .update(&base(now, wide), Config::default, |_| None)
            .unwrap();
        assert_eq!(helper.lane_change_state, State::Starting);
        assert!(helper.atc_lane_change);
        assert!(!helper.right.edge_available);
        assert!(!helper.right.lane_available);
    }

    #[test]
    fn non_ev4_freeway_pre_lane_starts_and_respects_stock_last_lane() {
        let mut helper = DesireHelper::new(false, None);
        let cfg = || Config {
            ev4: Settings {
                pre_lane: true,
                pre_lane_distance: 2000,
                ..Settings::default()
            },
            ..Config::default()
        };
        let mut now = 10.0;
        for _ in 0..25 {
            now += DT;
            let mut input = open_road_input(now);
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 1;
                r.count = 3;
            }
            helper.update(&input, cfg, |_| None).unwrap();
        }
        let mut started = false;
        for _ in 0..15 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "fork right prepare".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 1200.0;
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 1;
                r.count = 3;
            }
            helper.update(&input, cfg, |_| None).unwrap();
            if helper.lane_change_state == State::Starting {
                started = true;
                break;
            }
        }
        assert!(started);
        assert!(helper.atc_lane_change);
        assert_eq!(helper.auto_turn_signal, 2);
        assert!(helper.auto_turn_signal_lane_change);

        // Already in the rightmost stock lane: freeway pre-lane stays off, and
        // active "fork right" arms auto_lane_change_enable via stock_last_lane even on non-EV4.
        let mut last_helper = DesireHelper::new(false, None);
        let mut now = 10.0;
        for _ in 0..25 {
            now += DT;
            let mut input = open_road_input(now);
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 3;
                r.count = 3;
            }
            last_helper.update(&input, cfg, |_| None).unwrap();
        }
        for _ in 0..10 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "fork right prepare".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 1200.0;
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 3;
                r.count = 3;
            }
            last_helper.update(&input, cfg, |_| None).unwrap();
            assert_eq!(last_helper.lane_change_state, State::Off);
        }
        for _ in 0..3 {
            now += DT;
            let mut input = open_road_input(now);
            input.navigation.atc_type = "fork right".into();
            input.navigation.x_turn_info = 4;
            input.navigation.x_dist_to_turn = 300.0;
            if let Some(r) = input.ev4.as_mut() {
                r.controlled = true;
                r.lane = 3;
                r.count = 3;
            }
            last_helper.update(&input, cfg, |_| None).unwrap();
        }
        assert_eq!(last_helper.lane_change_state, State::PreLaneChange);
        assert!(last_helper.auto_lane_change_enable);
    }
}
