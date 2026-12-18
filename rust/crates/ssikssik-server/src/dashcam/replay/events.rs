//! Semantic replay event indexer matching `features/dashcam/replay_events.py`.
use capnp::dynamic_value;
use openpilot_ssikssik_state::value as cval;
use serde_json::{json, Map, Value as JsonValue};
use std::collections::{BTreeMap, HashMap};

pub const REPLAY_EVENT_INDEX_VERSION: i64 = 2;

const NAV_APPROACH_THRESHOLDS_M: &[i64] = &[300, 200, 100, 50, 20];

fn category_cooldown_ns(category: &str) -> u64 {
    match category {
        "control" => 500_000_000,
        "driver" => 800_000_000,
        "vehicle" => 350_000_000,
        "carrot" => 1_000_000_000,
        "warning" => 8_000_000_000,
        "turn" => 1_500_000_000,
        "nav" => 7_000_000_000,
        _ => 500_000_000,
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn field_bool(value: dynamic_value::Reader<'_>, name: &str, default: bool) -> bool {
    match cval::field(value, name) {
        dynamic_value::Reader::Void => default,
        other => cval::truth(other),
    }
}

fn field_int(value: dynamic_value::Reader<'_>, name: &str) -> i64 {
    cval::integer(cval::field(value, name)) as i64
}

fn field_float(value: dynamic_value::Reader<'_>, name: &str) -> f64 {
    cval::number(cval::field(value, name), 0.0)
}

fn field_text(value: dynamic_value::Reader<'_>, name: &str) -> String {
    let raw = cval::text(cval::field(value, name));
    let trimmed = raw.trim();
    trimmed.rsplit('.').next().unwrap_or("").to_owned()
}

fn present(value: dynamic_value::Reader<'_>) -> bool {
    if matches!(value, dynamic_value::Reader::Void) {
        return false;
    }
    let meta = cval::field(value, "meta");
    if !matches!(meta, dynamic_value::Reader::Void) {
        field_bool(meta, "present", false)
    } else {
        field_bool(value, "present", false)
    }
}

fn int_list(value: dynamic_value::Reader<'_>, name: &str, limit: usize) -> Vec<i64> {
    let dynamic_value::Reader::List(list) = cval::field(value, name) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity((list.len() as usize).min(limit));
    for idx in 0..list.len().min(limit as u32) {
        if let Ok(item) = list.get(idx) {
            out.push(cval::integer(item) as i64);
        }
    }
    out
}

#[derive(Clone, Debug)]
struct IndexedEvent {
    log_mono_ns: u64,
    category: &'static str,
    event_type: String,
    params: Map<String, JsonValue>,
    source_title: String,
    source_detail: String,
}

#[derive(Clone, Debug)]
struct Session {
    start_ns: u64,
    category: &'static str,
    start_type: &'static str,
    end_type: &'static str,
    params: Map<String, JsonValue>,
    minimum_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PrevValue {
    Bool(bool),
    Int(i64),
    Text(String),
    Distance(String, i64),
    LaneKey(i64, i64, i64, Vec<i64>),
    SpeedAlert(bool, (i64, i64, i64, i64)),
    SignalKey([(bool, bool); 5]),
}

#[derive(Default)]
pub struct ReplayEventIndexer {
    events: Vec<IndexedEvent>,
    previous: HashMap<String, PrevValue>,
    last_event_ns: HashMap<String, u64>,
    sessions: HashMap<String, Session>,
    last_lane_direction: String,
    has_ssikssik_navi: bool,
    finalized: bool,
}

impl ReplayEventIndexer {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        log_mono_ns: u64,
        category: &'static str,
        event_type: impl Into<String>,
        params: Map<String, JsonValue>,
        source_title: &str,
        source_detail: &str,
        dedupe_key: &str,
        cooldown_ns: Option<u64>,
    ) {
        if log_mono_ns == 0 {
            return;
        }
        let event_type = event_type.into();
        let key = format!("{category}:{event_type}:{dedupe_key}");
        let min_gap = cooldown_ns.unwrap_or_else(|| category_cooldown_ns(category));
        if let Some(&prev_ns) = self.last_event_ns.get(&key) {
            if prev_ns > 0 && log_mono_ns.saturating_sub(prev_ns) < min_gap {
                return;
            }
        }
        self.last_event_ns.insert(key, log_mono_ns);
        self.events.push(IndexedEvent {
            log_mono_ns,
            category,
            event_type,
            params,
            source_title: source_title.trim().to_owned(),
            source_detail: source_detail.trim().to_owned(),
        });
    }

    fn transition(
        &mut self,
        key: &str,
        value: bool,
        log_mono_ns: u64,
        category: &'static str,
        on_type: &str,
        off_type: &str,
        params: Map<String, JsonValue>,
    ) {
        let prev = self.previous.insert(key.to_owned(), PrevValue::Bool(value));
        let Some(PrevValue::Bool(prev)) = prev else {
            return;
        };
        if prev == value {
            return;
        }
        let event_type = if value { on_type } else { off_type };
        if !event_type.is_empty() {
            self.push(log_mono_ns, category, event_type, params, "", "", "", None);
        }
    }

    fn changed_text(
        &mut self,
        key: &str,
        value: String,
        log_mono_ns: u64,
        category: &'static str,
        event_type: &str,
        ignore: &[&str],
    ) {
        let prev = self
            .previous
            .insert(key.to_owned(), PrevValue::Text(value.clone()));
        let Some(PrevValue::Text(prev)) = prev else {
            return;
        };
        if prev == value || ignore.contains(&value.as_str()) {
            return;
        }
        let mut params = Map::new();
        params.insert("from".into(), json!(prev));
        params.insert("value".into(), json!(value));
        self.push(log_mono_ns, category, event_type, params, "", "", &value, None);
    }

    fn changed_int(
        &mut self,
        key: &str,
        value: i64,
        log_mono_ns: u64,
        category: &'static str,
        event_type: &str,
        ignore: &[i64],
    ) {
        let prev = self.previous.insert(key.to_owned(), PrevValue::Int(value));
        let Some(PrevValue::Int(prev)) = prev else {
            return;
        };
        if prev == value || ignore.contains(&value) {
            return;
        }
        let mut params = Map::new();
        params.insert("from".into(), json!(prev));
        params.insert("value".into(), json!(value));
        let dedupe = value.to_string();
        self.push(
            log_mono_ns,
            category,
            event_type,
            params,
            "",
            "",
            &dedupe,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn session(
        &mut self,
        key: &str,
        active: bool,
        log_mono_ns: u64,
        category: &'static str,
        start_type: &'static str,
        end_type: &'static str,
        minimum_ms: u64,
    ) {
        let prev = self.previous.insert(key.to_owned(), PrevValue::Bool(active));
        let Some(PrevValue::Bool(prev)) = prev else {
            return;
        };
        if active && !prev {
            self.sessions.insert(
                key.to_owned(),
                Session {
                    start_ns: log_mono_ns,
                    category,
                    start_type,
                    end_type,
                    params: Map::new(),
                    minimum_ns: minimum_ms * 1_000_000,
                },
            );
            return;
        }
        if !active && prev {
            let Some(session) = self.sessions.remove(key) else {
                return;
            };
            if log_mono_ns.saturating_sub(session.start_ns) < session.minimum_ns {
                return;
            }
            let duration_ms =
                ((log_mono_ns.saturating_sub(session.start_ns)) as f64 / 1_000_000.0).round()
                    as u64;
            let mut params = session.params;
            params.insert("durationMs".into(), json!(duration_ms));
            self.push(
                session.start_ns,
                session.category,
                session.start_type,
                params.clone(),
                "",
                "",
                "",
                Some(0),
            );
            self.push(
                log_mono_ns,
                session.category,
                session.end_type,
                params,
                "",
                "",
                "",
                Some(0),
            );
        }
    }

    fn warning_edge(
        &mut self,
        value: dynamic_value::Reader<'_>,
        field: &str,
        event_type: &str,
        log_mono_ns: u64,
        state_key: Option<&str>,
    ) {
        let active = field_bool(value, field, false);
        let key = state_key
            .map(str::to_owned)
            .unwrap_or_else(|| format!("carState.{field}"));
        let prev = self.previous.insert(key, PrevValue::Bool(active));
        if active && prev == Some(PrevValue::Bool(false)) {
            self.push(
                log_mono_ns,
                "warning",
                event_type,
                Map::new(),
                "",
                "",
                "",
                None,
            );
        }
    }

    pub fn ingest(
        &mut self,
        service: &str,
        mono_ns: u64,
        valid: bool,
        payload: dynamic_value::Reader<'_>,
    ) {
        if self.finalized || !valid || mono_ns == 0 || matches!(payload, dynamic_value::Reader::Void)
        {
            return;
        }
        match service {
            "selfdriveState" => self.ingest_selfdrive_state(payload, mono_ns),
            "carControl" => self.ingest_car_control(payload, mono_ns),
            "carState" => self.ingest_car_state(payload, mono_ns),
            "controlsState" => self.ingest_controls_state(payload, mono_ns),
            "longitudinalPlan" => self.ingest_longitudinal_plan(payload, mono_ns),
            "lateralPlan" => self.ingest_lateral_plan(payload, mono_ns),
            "carrotNavi" => self.ingest_carrot_navi(payload, mono_ns),
            "carrotMan" => self.ingest_carrot_man(payload, mono_ns),
            "driverMonitoringState" => self.ingest_driver_monitoring_state(payload, mono_ns),
            _ => {}
        }
    }

    fn ingest_selfdrive_state(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.transition(
            "selfdrive.enabled",
            field_bool(value, "enabled", false),
            mono_ns,
            "control",
            "control_engaged",
            "control_disengaged",
            Map::new(),
        );
        let overriding = field_text(value, "state").to_ascii_lowercase() == "overriding";
        self.transition(
            "selfdrive.overriding",
            overriding,
            mono_ns,
            "control",
            "control_override_start",
            "control_override_end",
            Map::new(),
        );
        self.transition(
            "selfdrive.experimental",
            field_bool(value, "experimentalMode", false),
            mono_ns,
            "control",
            "experimental_mode_on",
            "experimental_mode_off",
            Map::new(),
        );
        self.transition(
            "selfdrive.engageable",
            field_bool(value, "engageable", false),
            mono_ns,
            "control",
            "control_available",
            "control_unavailable",
            Map::new(),
        );
        self.changed_text(
            "selfdrive.personality",
            field_text(value, "personality"),
            mono_ns,
            "control",
            "driving_personality_changed",
            &[""],
        );
        let alert_type = field_text(value, "alertType");
        let alert_title = field_text(value, "alertText1");
        let alert_detail = field_text(value, "alertText2");
        let alert_status = field_text(value, "alertStatus").to_ascii_lowercase();
        let alert_key = if !alert_type.is_empty() || !alert_title.is_empty() {
            format!("{alert_type}|{alert_title}|{alert_detail}")
        } else {
            String::new()
        };
        let prev_alert = match self
            .previous
            .insert("selfdrive.alert".into(), PrevValue::Text(alert_key.clone()))
        {
            Some(PrevValue::Text(s)) => s,
            _ => String::new(),
        };
        if !alert_key.is_empty()
            && alert_key != prev_alert
            && !matches!(alert_status.as_str(), "" | "normal" | "0")
        {
            let mut params = Map::new();
            params.insert("alertStatus".into(), json!(alert_status));
            params.insert("alertType".into(), json!(alert_type));
            let dedupe = if !alert_type.is_empty() {
                alert_type.as_str()
            } else {
                alert_title.as_str()
            };
            self.push(
                mono_ns,
                "warning",
                "system_alert",
                params,
                &alert_title,
                &alert_detail,
                dedupe,
                None,
            );
        }
    }

    fn ingest_car_control(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.transition(
            "carControl.latActive",
            field_bool(value, "latActive", false),
            mono_ns,
            "control",
            "lateral_control_on",
            "lateral_control_off",
            Map::new(),
        );
        self.transition(
            "carControl.longActive",
            field_bool(value, "longActive", false),
            mono_ns,
            "control",
            "longitudinal_control_on",
            "longitudinal_control_off",
            Map::new(),
        );
        let cruise = cval::field(value, "cruiseControl");
        if matches!(cruise, dynamic_value::Reader::Void) {
            return;
        }
        self.transition(
            "carControl.override",
            field_bool(cruise, "override", false),
            mono_ns,
            "control",
            "control_override_start",
            "control_override_end",
            Map::new(),
        );
        self.transition(
            "carControl.cancel",
            field_bool(cruise, "cancel", false),
            mono_ns,
            "control",
            "cruise_cancel_requested",
            "",
            Map::new(),
        );
        self.transition(
            "carControl.resume",
            field_bool(cruise, "resume", false),
            mono_ns,
            "control",
            "cruise_resume_requested",
            "",
            Map::new(),
        );
    }

    fn ingest_car_state(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.session(
            "carState.gasPressed",
            field_bool(value, "gasPressed", false),
            mono_ns,
            "vehicle",
            "accelerator_pressed",
            "accelerator_released",
            100,
        );
        self.session(
            "carState.brakePressed",
            field_bool(value, "brakePressed", false),
            mono_ns,
            "vehicle",
            "brake_pressed",
            "brake_released",
            100,
        );
        self.session(
            "carState.steeringPressed",
            field_bool(value, "steeringPressed", false),
            mono_ns,
            "driver",
            "steering_override_start",
            "steering_override_end",
            180,
        );
        let left_blinker = field_bool(value, "leftBlinker", false);
        let right_blinker = field_bool(value, "rightBlinker", false);
        self.transition(
            "carState.leftBlinker",
            left_blinker,
            mono_ns,
            "vehicle",
            "left_blinker_on",
            "",
            Map::new(),
        );
        self.transition(
            "carState.rightBlinker",
            right_blinker,
            mono_ns,
            "vehicle",
            "right_blinker_on",
            "",
            Map::new(),
        );
        let cruise_state = cval::field(value, "cruiseState");
        if !matches!(cruise_state, dynamic_value::Reader::Void) {
            self.transition(
                "carState.cruiseEnabled",
                field_bool(cruise_state, "enabled", false),
                mono_ns,
                "control",
                "cruise_enabled",
                "cruise_disabled",
                Map::new(),
            );
        }
        self.changed_text(
            "carState.gear",
            field_text(value, "gearShifter"),
            mono_ns,
            "vehicle",
            "gear_changed",
            &["", "unknown"],
        );
        self.transition(
            "carState.standstill",
            field_bool(value, "standstill", false),
            mono_ns,
            "vehicle",
            "vehicle_stopped",
            "vehicle_moved",
            Map::new(),
        );
        self.transition(
            "carState.brakeHold",
            field_bool(value, "brakeHoldActive", false),
            mono_ns,
            "vehicle",
            "brake_hold_on",
            "brake_hold_off",
            Map::new(),
        );
        self.transition(
            "carState.parkingBrake",
            field_bool(value, "parkingBrake", false),
            mono_ns,
            "vehicle",
            "parking_brake_on",
            "parking_brake_off",
            Map::new(),
        );
        self.session(
            "carState.clutchPressed",
            field_bool(value, "clutchPressed", false),
            mono_ns,
            "vehicle",
            "clutch_pressed",
            "clutch_released",
            100,
        );
        self.changed_int(
            "carState.softHold",
            field_int(value, "softHoldActive"),
            mono_ns,
            "vehicle",
            "soft_hold_changed",
            &[],
        );
        self.changed_int(
            "carState.cruiseGap",
            field_int(value, "pcmCruiseGap"),
            mono_ns,
            "vehicle",
            "cruise_gap_changed",
            &[0],
        );
        self.changed_int(
            "carState.carrotCruise",
            field_int(value, "carrotCruise"),
            mono_ns,
            "carrot",
            "carrot_cruise_changed",
            &[],
        );
        self.transition(
            "carState.buttonEnable",
            field_bool(value, "buttonEnable", false),
            mono_ns,
            "vehicle",
            "enable_button_pressed",
            "",
            Map::new(),
        );

        for (field, event_type) in [
            ("stockAeb", "stock_aeb"),
            ("stockFcw", "stock_fcw"),
            ("canTimeout", "can_timeout"),
            ("steerFaultTemporary", "steering_fault_temporary"),
            ("steerFaultPermanent", "steering_fault_permanent"),
            ("accFaulted", "acc_fault"),
            ("vehicleSensorsInvalid", "vehicle_sensors_invalid"),
            ("lowSpeedAlert", "low_speed_steering_alert"),
            ("carFaultedNonCritical", "vehicle_fault"),
            ("espDisabled", "stability_control_disabled"),
            ("doorOpen", "door_open"),
            ("seatbeltUnlatched", "seatbelt_unlatched"),
        ] {
            self.warning_edge(value, field, event_type, mono_ns, None);
        }
        self.transition(
            "carState.leftBlindspotHazard",
            field_bool(value, "leftBlindspot", false) && left_blinker,
            mono_ns,
            "warning",
            "left_blindspot_warning",
            "",
            Map::new(),
        );
        self.transition(
            "carState.rightBlindspotHazard",
            field_bool(value, "rightBlindspot", false) && right_blinker,
            mono_ns,
            "warning",
            "right_blindspot_warning",
            "",
            Map::new(),
        );
        let can_valid = field_bool(value, "canValid", true);
        let prev_can_valid = self
            .previous
            .insert("carState.canValid".into(), PrevValue::Bool(can_valid));
        if prev_can_valid == Some(PrevValue::Bool(true)) && !can_valid {
            self.push(mono_ns, "warning", "can_invalid", Map::new(), "", "", "", None);
        }

        if let dynamic_value::Reader::List(buttons) = cval::field(value, "buttonEvents") {
            for idx in 0..buttons.len() {
                if let Ok(button) = buttons.get(idx) {
                    if !field_bool(button, "pressed", false) {
                        continue;
                    }
                    let mut button_type = field_text(button, "type");
                    if button_type.is_empty() {
                        button_type = "unknown".into();
                    }
                    let mut params = Map::new();
                    params.insert("button".into(), json!(button_type));
                    self.push(
                        mono_ns,
                        "vehicle",
                        "vehicle_button_pressed",
                        params,
                        "",
                        "",
                        &button_type,
                        Some(180_000_000),
                    );
                }
            }
        }
    }

    fn ingest_controls_state(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.transition(
            "controls.forceDecel",
            field_bool(value, "forceDecel", false),
            mono_ns,
            "warning",
            "forced_deceleration",
            "",
            Map::new(),
        );
        let state = field_text(value, "longControlState").to_ascii_lowercase();
        let prev = self.previous.insert(
            "controls.longControlState".into(),
            PrevValue::Text(state.clone()),
        );
        let Some(PrevValue::Text(prev)) = prev else {
            return;
        };
        if prev == state {
            return;
        }
        if state == "stopping" {
            self.push(
                mono_ns,
                "carrot",
                "longitudinal_stopping",
                Map::new(),
                "",
                "",
                "",
                None,
            );
        } else if state == "starting" {
            self.push(
                mono_ns,
                "carrot",
                "longitudinal_starting",
                Map::new(),
                "",
                "",
                "",
                None,
            );
        }
    }

    fn ingest_longitudinal_plan(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.transition(
            "longPlan.hasLead",
            field_bool(value, "hasLead", false),
            mono_ns,
            "carrot",
            "lead_acquired",
            "lead_lost",
            Map::new(),
        );
        self.transition(
            "longPlan.shouldStop",
            field_bool(value, "shouldStop", false),
            mono_ns,
            "carrot",
            "planned_stop_start",
            "planned_stop_end",
            Map::new(),
        );
        self.warning_edge(
            value,
            "fcw",
            "forward_collision_warning",
            mono_ns,
            Some("longPlan.fcw"),
        );
        self.changed_int(
            "longPlan.drivingMode",
            field_int(value, "myDrivingMode"),
            mono_ns,
            "carrot",
            "driving_mode_changed",
            &[],
        );
    }

    fn ingest_lateral_plan(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        let lane_state = field_text(value, "laneChangeState").to_ascii_lowercase();
        let direction = field_text(value, "laneChangeDirection").to_ascii_lowercase();
        let prev_state = match self.previous.insert(
            "lateralPlan.laneChangeState".into(),
            PrevValue::Text(lane_state.clone()),
        ) {
            Some(PrevValue::Text(s)) => Some(s),
            _ => None,
        };
        if !matches!(direction.as_str(), "" | "none") {
            self.last_lane_direction = direction.clone();
        }
        let was_active = prev_state
            .as_deref()
            .is_some_and(|s| !matches!(s, "" | "off" | "0"));
        let active = !matches!(lane_state.as_str(), "" | "off" | "0");
        if !was_active && active {
            let event_type = match direction.as_str() {
                "left" => "lane_change_left",
                "right" => "lane_change_right",
                _ => "lane_change",
            };
            let mut params = Map::new();
            params.insert("direction".into(), json!(direction));
            self.push(
                mono_ns,
                "turn",
                event_type,
                params,
                "",
                "",
                &direction,
                None,
            );
        } else if was_active && !active {
            let dir = std::mem::take(&mut self.last_lane_direction);
            let mut params = Map::new();
            params.insert("direction".into(), json!(dir));
            self.push(
                mono_ns,
                "turn",
                "lane_change_completed",
                params,
                "",
                "",
                &dir,
                None,
            );
        }
    }

    fn guidance_key(guidance: dynamic_value::Reader<'_>) -> String {
        if !present(guidance) {
            return String::new();
        }
        let turn_type = field_int(guidance, "turnType");
        let point = if field_bool(guidance, "pointValid", false) {
            format!(
                "{:.7},{:.7}",
                field_float(guidance, "latitude"),
                field_float(guidance, "longitude")
            )
        } else {
            let main = field_text(guidance, "mainText");
            if !main.is_empty() {
                main
            } else {
                field_text(guidance, "roadName")
            }
        };
        format!("{turn_type}|{point}")
    }

    fn push_guidance(&mut self, guidance: dynamic_value::Reader<'_>, slot: &str, mono_ns: u64) {
        let key = Self::guidance_key(guidance);
        let state_key = format!("carrotNavi.guidance.{slot}");
        let prev_key = match self.previous.get(&state_key) {
            Some(PrevValue::Text(s)) => s.clone(),
            _ => String::new(),
        };
        let prev_next = match self.previous.get("carrotNavi.guidance.next") {
            Some(PrevValue::Text(s)) => s.clone(),
            _ => String::new(),
        };
        self.previous
            .insert(state_key, PrevValue::Text(key.clone()));

        if key.is_empty() {
            if !prev_key.is_empty() {
                self.push(
                    mono_ns,
                    "nav",
                    format!("navigation_maneuver_{slot}_cleared"),
                    Map::new(),
                    "",
                    "",
                    slot,
                    Some(0),
                );
            }
            if slot == "current" {
                self.previous.remove("carrotNavi.guidance.currentDistance");
            }
            return;
        }

        let distance_m = field_int(guidance, "distanceM").max(0);
        let turn_type = field_int(guidance, "turnType");
        let road_name = field_text(guidance, "roadName");
        let main_text = field_text(guidance, "mainText");
        let title = if !main_text.is_empty() {
            main_text
        } else {
            road_name.clone()
        };
        let detail = if road_name != title {
            road_name.as_str()
        } else {
            ""
        };
        let mut params = Map::new();
        params.insert("turnType".into(), json!(turn_type));
        params.insert("distanceM".into(), json!(distance_m));
        params.insert("roadName".into(), json!(road_name));
        if slot == "current" && key == prev_next && key != prev_key {
            params.insert("promotedFromNext".into(), json!(true));
        }
        if key != prev_key {
            self.push(
                mono_ns,
                "nav",
                format!("navigation_maneuver_{slot}"),
                params.clone(),
                &title,
                detail,
                &key,
                Some(0),
            );
        }

        if slot != "current" || distance_m <= 0 {
            return;
        }
        let prev_distance = self.previous.insert(
            "carrotNavi.guidance.currentDistance".into(),
            PrevValue::Distance(key.clone(), distance_m),
        );
        let mut thresholds = Vec::new();
        match prev_distance {
            Some(PrevValue::Distance(prev_k, before_m)) if prev_k == key => {
                if distance_m < before_m {
                    for &threshold in NAV_APPROACH_THRESHOLDS_M {
                        if before_m > threshold && threshold >= distance_m {
                            thresholds.push(threshold);
                        }
                    }
                }
            }
            _ => {
                if let Some(&min_eligible) = NAV_APPROACH_THRESHOLDS_M
                    .iter()
                    .filter(|&&t| distance_m <= t)
                    .min()
                {
                    thresholds.push(min_eligible);
                }
            }
        }
        for threshold_m in thresholds {
            let mut p = params.clone();
            p.insert("thresholdM".into(), json!(threshold_m));
            let dedupe = format!("{key}:{threshold_m}");
            self.push(
                mono_ns,
                "nav",
                "navigation_approach",
                p,
                &title,
                detail,
                &dedupe,
                Some(0),
            );
        }
    }

    fn ingest_lane_guidance(&mut self, lane: dynamic_value::Reader<'_>, mono_ns: u64) {
        let visible = present(lane) && field_bool(lane, "visible", false);
        let available = int_list(lane, "available", 16);
        let lane_key = PrevValue::LaneKey(
            field_int(lane, "count"),
            field_int(lane, "currentLane"),
            field_int(lane, "turnCode"),
            available.clone(),
        );
        let prev_visible = self
            .previous
            .insert("carrotNavi.lane.visible".into(), PrevValue::Bool(visible));
        let prev_key = self
            .previous
            .insert("carrotNavi.lane.key".into(), lane_key.clone());
        if visible && (prev_visible != Some(PrevValue::Bool(true)) || prev_key.as_ref() != Some(&lane_key))
        {
            let PrevValue::LaneKey(count, current, turn_code, _) = &lane_key else {
                unreachable!()
            };
            let mut params = Map::new();
            params.insert("laneCount".into(), json!(count));
            params.insert("currentLane".into(), json!(current));
            params.insert("turnCode".into(), json!(turn_code));
            params.insert("available".into(), json!(available));
            params.insert("distanceM".into(), json!(field_int(lane, "distanceM").max(0)));
            let event_type = if prev_visible != Some(PrevValue::Bool(true)) {
                "lane_guidance_shown"
            } else {
                "lane_guidance_changed"
            };
            let dedupe = format!("{lane_key:?}");
            self.push(mono_ns, "nav", event_type, params, "", "", &dedupe, Some(0));
        } else if !visible && prev_visible == Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "lane_guidance_hidden",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        }
    }

    fn ingest_speed_alert(
        &mut self,
        speed: dynamic_value::Reader<'_>,
        mono_ns: u64,
        secondary: bool,
    ) {
        let prefix = if secondary { "secondarySdi" } else { "sdi" };
        let source = if secondary { "secondary" } else { "primary" };
        let present_flag = field_bool(speed, &format!("{prefix}Present"), false);
        let alert_key = (
            field_int(speed, &format!("{prefix}Type")),
            field_int(speed, &format!("{prefix}SpeedLimitKph")),
            field_int(speed, &format!("{prefix}SectionType")),
            field_int(speed, &format!("{prefix}BlockType")),
        );
        let state_key = format!("carrotNavi.speedAlert.{source}");
        let prev = self
            .previous
            .insert(state_key, PrevValue::SpeedAlert(present_flag, alert_key));
        let mut params = Map::new();
        params.insert("source".into(), json!(source));
        params.insert("sdiType".into(), json!(alert_key.0));
        params.insert("speedLimitKph".into(), json!(alert_key.1));
        params.insert(
            "distanceM".into(),
            json!(field_int(speed, &format!("{prefix}DistanceM")).max(0)),
        );
        params.insert("sectionType".into(), json!(alert_key.2));
        params.insert("blockType".into(), json!(alert_key.3));
        let dedupe = format!("{source}:{alert_key:?}");
        match (present_flag, prev) {
            (true, Some(PrevValue::SpeedAlert(true, prev_key))) if prev_key != alert_key => {
                self.push(
                    mono_ns,
                    "nav",
                    "speed_alert_changed",
                    params,
                    "",
                    "",
                    &dedupe,
                    Some(0),
                );
            }
            (true, Some(PrevValue::SpeedAlert(true, _))) => {}
            (true, _) => {
                self.push(
                    mono_ns,
                    "nav",
                    "speed_alert_shown",
                    params,
                    "",
                    "",
                    &dedupe,
                    Some(0),
                );
            }
            (false, Some(PrevValue::SpeedAlert(true, _))) => {
                let mut p = Map::new();
                p.insert("source".into(), json!(source));
                self.push(
                    mono_ns,
                    "nav",
                    "speed_alert_cleared",
                    p,
                    "",
                    "",
                    "",
                    Some(0),
                );
            }
            (false, _) => {}
        }
    }

    fn ingest_navigation_speed(&mut self, speed: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.ingest_speed_alert(speed, mono_ns, false);
        self.ingest_speed_alert(speed, mono_ns, true);

        let road_limit = if field_bool(speed, "roadLimitValid", false) {
            field_int(speed, "roadLimitKph")
        } else {
            0
        };
        let prev_limit = self
            .previous
            .insert("carrotNavi.roadLimitKph".into(), PrevValue::Int(road_limit));
        if let Some(PrevValue::Int(prev)) = prev_limit {
            if prev > 0 && road_limit > 0 && road_limit != prev {
                let mut params = Map::new();
                params.insert("from".into(), json!(prev));
                params.insert("value".into(), json!(road_limit));
                let dedupe = road_limit.to_string();
                self.push(
                    mono_ns,
                    "nav",
                    "road_speed_limit_changed",
                    params,
                    "",
                    "",
                    &dedupe,
                    Some(0),
                );
            }
        }

        let section_active =
            field_bool(speed, "sectionPresent", false) && field_bool(speed, "sectionActive", false);
        let prev_active = self.previous.insert(
            "carrotNavi.section.active".into(),
            PrevValue::Bool(section_active),
        );
        let mut section_params = Map::new();
        section_params.insert(
            "speedLimitKph".into(),
            json!(field_int(speed, "sectionSpeedLimitKph")),
        );
        section_params.insert(
            "averageKph".into(),
            json!(round1(field_float(speed, "sectionAverageKph"))),
        );
        section_params.insert(
            "remainingDistanceM".into(),
            json!(round1(
                field_float(speed, "sectionRemainingDistanceM").max(0.0)
            )),
        );
        if section_active && prev_active != Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "section_control_started",
                section_params.clone(),
                "",
                "",
                "",
                Some(0),
            );
        } else if !section_active && prev_active == Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "section_control_ended",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        }
        if section_active {
            self.transition(
                "carrotNavi.section.suspended",
                field_bool(speed, "sectionSuspended", false),
                mono_ns,
                "nav",
                "section_control_suspended",
                "section_control_resumed",
                section_params.clone(),
            );
            self.transition(
                "carrotNavi.section.offRoute",
                field_bool(speed, "sectionOffRoute", false),
                mono_ns,
                "nav",
                "section_control_off_route",
                "section_control_recovered",
                section_params,
            );
        }
    }

    fn ingest_traffic_signal(&mut self, signal: dynamic_value::Reader<'_>, mono_ns: u64) {
        let visible = field_bool(signal, "visible", false);
        let names = ["red", "left", "green", "right", "uturn"];
        let mut key = [(false, false); 5];
        for (idx, name) in names.iter().enumerate() {
            key[idx] = (
                field_bool(signal, &format!("{name}Valid"), false),
                field_bool(signal, &format!("{name}On"), false),
            );
        }
        let prev_visible = self
            .previous
            .insert("carrotNavi.signal.visible".into(), PrevValue::Bool(visible));
        let prev_key = self
            .previous
            .insert("carrotNavi.signal.key".into(), PrevValue::SignalKey(key));
        let mut params = Map::new();
        params.insert(
            "distanceM".into(),
            json!(field_int(signal, "distanceM").max(0)),
        );
        for (idx, name) in names.iter().enumerate() {
            params.insert(
                (*name).into(),
                if key[idx].0 {
                    json!(key[idx].1)
                } else {
                    JsonValue::Null
                },
            );
        }
        if visible
            && (prev_visible != Some(PrevValue::Bool(true))
                || prev_key != Some(PrevValue::SignalKey(key)))
        {
            let event_type = if prev_visible != Some(PrevValue::Bool(true)) {
                "traffic_signal_shown"
            } else {
                "traffic_signal_changed"
            };
            let dedupe = format!("{key:?}");
            self.push(mono_ns, "nav", event_type, params, "", "", &dedupe, Some(0));
        } else if !visible && prev_visible == Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "traffic_signal_hidden",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        }
    }

    fn ingest_crossroad(&mut self, crossroad: dynamic_value::Reader<'_>, mono_ns: u64) {
        let visible = field_bool(crossroad, "visible", false);
        let image_code = field_int(crossroad, "imageCode");
        let prev_visible = self.previous.insert(
            "carrotNavi.crossroad.visible".into(),
            PrevValue::Bool(visible),
        );
        let prev_code = self.previous.insert(
            "carrotNavi.crossroad.imageCode".into(),
            PrevValue::Int(image_code),
        );
        if visible
            && (prev_visible != Some(PrevValue::Bool(true))
                || prev_code != Some(PrevValue::Int(image_code)))
        {
            let mut params = Map::new();
            params.insert("imageCode".into(), json!(image_code));
            params.insert(
                "distanceM".into(),
                json!(field_int(crossroad, "distanceM").max(0)),
            );
            let event_type = if prev_visible != Some(PrevValue::Bool(true)) {
                "crossroad_guidance_shown"
            } else {
                "crossroad_guidance_changed"
            };
            let dedupe = image_code.to_string();
            self.push(mono_ns, "nav", event_type, params, "", "", &dedupe, Some(0));
        } else if !visible && prev_visible == Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "crossroad_guidance_hidden",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        }
    }

    fn ingest_carrot_navi(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        let connected = field_bool(value, "connected", false);
        if connected {
            self.has_ssikssik_navi = true;
        }
        let prev_connected = self
            .previous
            .insert("carrotNavi.connected".into(), PrevValue::Bool(connected));
        if let Some(PrevValue::Bool(prev)) = prev_connected {
            if prev != connected {
                self.push(
                    mono_ns,
                    "nav",
                    if connected {
                        "navi_connected"
                    } else {
                        "navi_disconnected"
                    },
                    Map::new(),
                    "",
                    "",
                    "",
                    Some(0),
                );
            }
        }
        let session_key = field_text(value, "sessionId");
        let prev_session = self.previous.insert(
            "carrotNavi.session".into(),
            PrevValue::Text(session_key.clone()),
        );
        if let Some(PrevValue::Text(prev)) = prev_session {
            if !prev.is_empty() && !session_key.is_empty() && prev != session_key {
                self.push(
                    mono_ns,
                    "nav",
                    "navigation_session_changed",
                    Map::new(),
                    "",
                    "",
                    "",
                    Some(0),
                );
            }
        }
        let status = cval::field(value, "navigationStatus");
        let active = connected
            && field_bool(status, "guidanceActive", false)
            && field_bool(status, "routePresent", false);
        let prev_active = self.previous.insert(
            "carrotNavi.navigation.active".into(),
            PrevValue::Bool(active),
        );
        if active && prev_active != Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "navigation_active",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        } else if !active && prev_active == Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "navigation_ended",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        }
        let off_route = connected && field_bool(status, "offRoute", false);
        let prev_off_route = self.previous.insert(
            "carrotNavi.navigation.offRoute".into(),
            PrevValue::Bool(off_route),
        );
        if off_route && prev_off_route != Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "navigation_off_route",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        } else if !off_route && prev_off_route == Some(PrevValue::Bool(true)) {
            self.push(
                mono_ns,
                "nav",
                "navigation_route_recovered",
                Map::new(),
                "",
                "",
                "",
                Some(0),
            );
        }

        let source = if connected {
            value
        } else {
            dynamic_value::Reader::Void
        };
        self.push_guidance(cval::field(source, "guidanceCurrent"), "current", mono_ns);
        self.push_guidance(cval::field(source, "guidanceNext"), "next", mono_ns);
        self.ingest_lane_guidance(cval::field(source, "laneCurrent"), mono_ns);
        self.ingest_navigation_speed(cval::field(source, "speed"), mono_ns);
        self.ingest_traffic_signal(cval::field(source, "trafficSignal"), mono_ns);
        self.ingest_crossroad(cval::field(source, "crossroad"), mono_ns);
    }

    fn ingest_carrot_man(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.changed_int(
            "carrotMan.activeCarrot",
            field_int(value, "activeCarrot"),
            mono_ns,
            "carrot",
            "carrot_mode_changed",
            &[],
        );
        self.transition(
            "carrotMan.speedControl",
            field_int(value, "xSpdType") > 0,
            mono_ns,
            "carrot",
            "carrot_speed_control_start",
            "carrot_speed_control_end",
            Map::new(),
        );
        let turn_info = field_int(value, "xTurnInfo");
        let mut turn_params = Map::new();
        turn_params.insert("turnInfo".into(), json!(turn_info));
        self.transition(
            "carrotMan.turnControl",
            turn_info != 0,
            mono_ns,
            "carrot",
            "carrot_turn_control_start",
            "carrot_turn_control_end",
            turn_params,
        );
        let command_index = field_int(value, "carrotCmdIndex");
        let prev_idx = self.previous.insert(
            "carrotMan.commandIndex".into(),
            PrevValue::Int(command_index),
        );
        let command = field_text(value, "carrotCmd");
        let argument = field_text(value, "carrotArg");
        if let Some(PrevValue::Int(prev)) = prev_idx {
            if prev != command_index && !command.is_empty() {
                let mut params = Map::new();
                params.insert("command".into(), json!(command));
                params.insert("argument".into(), json!(argument));
                let detail = if argument.is_empty() {
                    command.clone()
                } else {
                    format!("{command} {argument}")
                };
                let dedupe = format!("{command_index}:{command}:{argument}");
                self.push(
                    mono_ns,
                    "carrot",
                    "carrot_command_received",
                    params,
                    "",
                    &detail,
                    &dedupe,
                    Some(0),
                );
            }
        }
        let main_text = field_text(value, "szTBTMainText");
        let title = if !main_text.is_empty() {
            main_text
        } else {
            field_text(value, "szPosRoadName")
        };
        let distance_m = field_int(value, "xDistToTurn").max(0);
        let nav_key = if turn_info != 0 {
            format!("{turn_info}|{title}")
        } else {
            String::new()
        };
        let prev_nav = match self
            .previous
            .insert("carrotMan.navigation".into(), PrevValue::Text(nav_key.clone()))
        {
            Some(PrevValue::Text(s)) => s,
            _ => String::new(),
        };
        if !nav_key.is_empty() && nav_key != prev_nav {
            let mut params = Map::new();
            params.insert("turnInfo".into(), json!(turn_info));
            params.insert("distanceM".into(), json!(distance_m));
            self.push(
                mono_ns,
                "nav",
                "navigation_maneuver",
                params,
                &title,
                "",
                &nav_key,
                None,
            );
        }
    }

    fn ingest_driver_monitoring_state(&mut self, value: dynamic_value::Reader<'_>, mono_ns: u64) {
        self.transition(
            "driver.lockout",
            field_bool(value, "lockout", false),
            mono_ns,
            "warning",
            "driver_monitoring_lockout",
            "",
            Map::new(),
        );
        let alert_level = field_text(value, "alertLevel").to_ascii_lowercase();
        let prev_level = self.previous.insert(
            "driver.alertLevel".into(),
            PrevValue::Text(alert_level.clone()),
        );
        if let Some(PrevValue::Text(prev)) = prev_level {
            if prev != alert_level {
                if !matches!(alert_level.as_str(), "" | "none" | "0") {
                    let mut params = Map::new();
                    params.insert("level".into(), json!(alert_level));
                    self.push(
                        mono_ns,
                        "driver",
                        "driver_attention_warning",
                        params,
                        "",
                        "",
                        &alert_level,
                        None,
                    );
                } else if !matches!(prev.as_str(), "" | "none" | "0") {
                    self.push(
                        mono_ns,
                        "driver",
                        "driver_attention_restored",
                        Map::new(),
                        "",
                        "",
                        "",
                        None,
                    );
                }
            }
        }
        let vision = cval::field(value, "visionPolicyState");
        if !matches!(vision, dynamic_value::Reader::Void) {
            self.session(
                "driver.distracted",
                field_bool(vision, "isDistracted", false),
                mono_ns,
                "driver",
                "driver_distracted",
                "driver_attention_restored",
                750,
            );
        }
    }

    pub fn finalize(&mut self, base_log_mono_ns: u64, duration_ms: u64) -> Vec<JsonValue> {
        if !self.finalized {
            self.finalized = true;
            let end_ns = base_log_mono_ns.saturating_add(duration_ms.saturating_mul(1_000_000));
            let pending: Vec<Session> = self.sessions.drain().map(|(_, s)| s).collect();
            for session in pending {
                if end_ns.saturating_sub(session.start_ns) < session.minimum_ns {
                    continue;
                }
                let duration =
                    ((end_ns.saturating_sub(session.start_ns)) as f64 / 1_000_000.0).round() as u64;
                let mut params = session.params;
                params.insert("durationMs".into(), json!(duration));
                self.push(
                    session.start_ns,
                    session.category,
                    session.start_type,
                    params,
                    "",
                    "",
                    "",
                    Some(0),
                );
            }
        }

        let mut filtered: Vec<&IndexedEvent> = self
            .events
            .iter()
            .filter(|item| !(self.has_ssikssik_navi && item.event_type == "navigation_maneuver"))
            .collect();
        filtered.sort_by_key(|item| item.log_mono_ns);

        let mut normalized = Vec::new();
        for item in filtered {
            let delta = (item.log_mono_ns as i128) - (base_log_mono_ns as i128);
            let time_ms = (delta as f64 / 1_000_000.0).round() as i64;
            if time_ms < 0 || time_ms as u64 > duration_ms {
                continue;
            }
            let source_tag = if matches!(
                item.event_type.as_str(),
                "carrot_mode_changed"
                    | "carrot_speed_control_start"
                    | "carrot_speed_control_end"
                    | "carrot_turn_control_start"
                    | "carrot_turn_control_end"
                    | "carrot_command_received"
                    | "navigation_maneuver"
            ) {
                "CarrotMan"
            } else if [
                "navigation_",
                "navi_",
                "lane_guidance_",
                "speed_alert_",
                "road_speed_",
                "section_control_",
                "traffic_signal_",
                "crossroad_guidance_",
            ]
            .iter()
            .any(|prefix| item.event_type.starts_with(prefix))
            {
                "CarrotNavi"
            } else {
                ""
            };
            let id = format!("event-{time_ms}-{}", normalized.len());
            normalized.push(json!({
                "id": id,
                "timeMs": time_ms,
                "category": item.category,
                "type": item.event_type,
                "params": item.params,
                "sourceTitle": item.source_title,
                "sourceDetail": item.source_detail,
                "sourceTag": source_tag,
            }));
        }
        normalized
    }
}

pub fn insert_event_index_metadata(map: &mut Map<String, JsonValue>, events: Vec<JsonValue>) {
    let mut category_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut type_counts: BTreeMap<String, u64> = BTreeMap::new();
    for event in &events {
        let category = event
            .get("category")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("event");
        let event_type = event
            .get("type")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown");
        *category_counts.entry(category.to_owned()).or_insert(0) += 1;
        *type_counts.entry(event_type.to_owned()).or_insert(0) += 1;
    }
    map.insert(
        "eventIndexVersion".into(),
        json!(REPLAY_EVENT_INDEX_VERSION),
    );
    map.insert("eventCount".into(), json!(events.len()));
    map.insert("eventIndex".into(), JsonValue::Array(events));
    map.insert("eventCategoryCounts".into(), json!(category_counts));
    map.insert("eventTypeCounts".into(), json!(type_counts));
}
