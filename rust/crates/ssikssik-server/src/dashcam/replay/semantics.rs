//! Semantic metadata registry matching `features/dashcam/replay_semantics/`.
use regex::Regex;
use serde_json::{json, Map, Value as JsonValue};
use std::{
    collections::HashMap,
    sync::OnceLock,
};

pub const CATALOG_VERSION: i64 = 2;
pub const SEMANTIC_VERSION: i64 = 1;
pub const STATISTICS_VERSION: i64 = 1;

const FIELD_UNITS_JSON: &str = include_str!(
    "../../../../../../openpilot/selfdrive/ssikssik/server/features/dashcam/replay_semantics/field_units.v1.json"
);
const SERVICES_JSON: &str = include_str!(
    "../../../../../../openpilot/selfdrive/ssikssik/server/features/dashcam/replay_semantics/services.v1.json"
);

pub const GROUPS: &[(&str, &str)] = &[
    ("control", "replay_group_control"),
    ("vehicle", "replay_group_vehicle"),
    ("navigation", "replay_group_navigation"),
    ("planning", "replay_group_planning"),
    ("perception", "replay_group_perception"),
    ("location", "replay_group_location"),
    ("sensors", "replay_group_sensors"),
    ("camera", "replay_group_camera"),
    ("device", "replay_group_device"),
    ("connectivity", "replay_group_connectivity"),
    ("diagnostics", "replay_group_diagnostics"),
    ("raw", "replay_group_raw"),
];

const CURATED_FIELD_UNITS: &[(&str, &str)] = &[
    ("carState.vEgo", "m/s"),
    ("carState.vEgoRaw", "m/s"),
    ("carState.vEgoCluster", "m/s"),
    ("carState.aEgo", "m/s^2"),
    ("carState.steeringAngleDeg", "deg"),
    ("carState.steeringRateDeg", "deg/s"),
    ("carState.yawRate", "rad/s"),
    ("radarState.leadOne.dRel", "m"),
    ("radarState.leadOne.yRel", "m"),
    ("radarState.leadOne.vRel", "m/s"),
    ("radarState.leadOne.aRel", "m/s^2"),
    ("radarState.leadTwo.dRel", "m"),
    ("radarState.leadTwo.yRel", "m"),
    ("radarState.leadTwo.vRel", "m/s"),
    ("radarState.leadTwo.aRel", "m/s^2"),
    ("gpsLocation.latitude", "deg"),
    ("gpsLocation.longitude", "deg"),
    ("gpsLocation.altitude", "m"),
    ("gpsLocation.speed", "m/s"),
    ("gpsLocation.bearingDeg", "deg"),
    ("gpsLocation.horizontalAccuracy", "m"),
    ("gpsLocation.vNED[]", "m/s"),
    ("gpsLocation.verticalAccuracy", "m"),
    ("gpsLocation.bearingAccuracyDeg", "deg"),
    ("gpsLocationExternal.latitude", "deg"),
    ("gpsLocationExternal.longitude", "deg"),
    ("gpsLocationExternal.altitude", "m"),
    ("gpsLocationExternal.speed", "m/s"),
    ("gpsLocationExternal.bearingDeg", "deg"),
    ("gpsLocationExternal.horizontalAccuracy", "m"),
    ("gpsLocationExternal.vNED[]", "m/s"),
    ("gpsLocationExternal.verticalAccuracy", "m"),
    ("gpsLocationExternal.bearingAccuracyDeg", "deg"),
    ("roadCameraState.timestampSof", "ns"),
    ("roadCameraState.timestampEof", "ns"),
    ("driverCameraState.timestampSof", "ns"),
    ("driverCameraState.timestampEof", "ns"),
    ("wideRoadCameraState.timestampSof", "ns"),
    ("wideRoadCameraState.timestampEof", "ns"),
    ("carControl.actuators.torque", "ratio"),
    ("carControl.actuators.steeringAngleDeg", "deg"),
    ("carControl.actuators.accel", "m/s^2"),
    ("carControl.actuators.gas", "ratio"),
    ("carControl.actuators.brake", "ratio"),
    ("carControl.actuators.speed", "m/s"),
    ("carControl.actuators.jerk", "m/s^3"),
    ("carControl.actuators.aTarget", "m/s^2"),
    ("carOutput.actuatorsOutput.torque", "ratio"),
    ("carOutput.actuatorsOutput.steeringAngleDeg", "deg"),
    ("carOutput.actuatorsOutput.accel", "m/s^2"),
    ("carOutput.actuatorsOutput.gas", "ratio"),
    ("carOutput.actuatorsOutput.brake", "ratio"),
    ("carOutput.actuatorsOutput.speed", "m/s"),
    ("carOutput.actuatorsOutput.jerk", "m/s^3"),
    ("carOutput.actuatorsOutput.aTarget", "m/s^2"),
    ("longitudinalPlan.aTarget", "m/s^2"),
    ("longitudinalPlan.aTargetBase", "m/s^2"),
    ("longitudinalPlan.leadPreviewSeconds", "s"),
    ("longitudinalPlan.leadPreviewActionTime", "s"),
    ("longitudinalPlan.leadPreviewAccel", "m/s^2"),
];

#[derive(Clone, Debug)]
pub struct ServiceSemantics {
    pub group: &'static str,
    pub group_label_key: &'static str,
    pub domain: String,
    pub purpose: String,
    pub recommended_view: String,
    pub privacy: String,
    pub source: &'static str,
}

impl ServiceSemantics {
    pub fn insert_fields(&self, map: &mut Map<String, JsonValue>) {
        map.insert("group".into(), json!(self.group));
        map.insert("groupLabelKey".into(), json!(self.group_label_key));
        map.insert("domain".into(), json!(self.domain));
        map.insert("purposeKo".into(), json!(self.purpose));
        map.insert(
            "serviceRecommendedView".into(),
            json!(self.recommended_view),
        );
        map.insert("servicePrivacy".into(), json!(self.privacy));
        map.insert("semanticSource".into(), json!(self.source));
    }
}

#[derive(Clone, Debug)]
pub struct FieldSemantics {
    pub group: &'static str,
    pub unit: String,
    pub unit_status: String,
    pub unit_basis: String,
    pub privacy: String,
    pub recommended_view: &'static str,
    pub statistics_policy: &'static str,
    pub sequence_like: bool,
    pub display_precision: Option<i64>,
    pub source: &'static str,
}

impl FieldSemantics {
    pub fn insert_fields(&self, map: &mut Map<String, JsonValue>) {
        map.insert("group".into(), json!(self.group));
        map.insert("unit".into(), json!(self.unit));
        map.insert("unitStatus".into(), json!(self.unit_status));
        map.insert("unitBasis".into(), json!(self.unit_basis));
        map.insert("privacy".into(), json!(self.privacy));
        map.insert("recommendedView".into(), json!(self.recommended_view));
        map.insert("statisticsPolicy".into(), json!(self.statistics_policy));
        map.insert("sequenceLike".into(), json!(self.sequence_like));
        map.insert("displayPrecision".into(), json!(self.display_precision));
        map.insert("labelKey".into(), json!(""));
        map.insert("semanticSource".into(), json!(self.source));
        map.insert("semanticVersion".into(), json!(SEMANTIC_VERSION));
        map.insert("statisticsVersion".into(), json!(STATISTICS_VERSION));
    }
}

struct FieldOverride {
    unit: String,
    unit_status: String,
    unit_basis: String,
}

struct ServiceOverride {
    domain: String,
    purpose: String,
    recommended_view: String,
    privacy: String,
}

struct Resources {
    field_version: i64,
    service_version: i64,
    schema_commit: String,
    schema_branch: String,
    fields: HashMap<String, FieldOverride>,
    services: HashMap<String, ServiceOverride>,
    curated: HashMap<&'static str, &'static str>,
}

fn resources() -> &'static Resources {
    static RESOURCES: OnceLock<Resources> = OnceLock::new();
    RESOURCES.get_or_init(|| {
        let fields_root: JsonValue =
            serde_json::from_str(FIELD_UNITS_JSON).unwrap_or_else(|_| json!({}));
        let services_root: JsonValue =
            serde_json::from_str(SERVICES_JSON).unwrap_or_else(|_| json!({}));

        let field_version = fields_root
            .get("version")
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        let service_version = services_root
            .get("version")
            .and_then(JsonValue::as_i64)
            .unwrap_or(0);
        let schema_commit = fields_root
            .get("schemaCommit")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                services_root
                    .get("schemaCommit")
                    .and_then(JsonValue::as_str)
            })
            .unwrap_or("")
            .to_owned();
        let schema_branch = fields_root
            .get("schemaBranch")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                services_root
                    .get("schemaBranch")
                    .and_then(JsonValue::as_str)
            })
            .unwrap_or("")
            .to_owned();

        let mut fields = HashMap::new();
        if let Some(map) = fields_root.get("fields").and_then(JsonValue::as_object) {
            for (path, entry) in map {
                if let Some(obj) = entry.as_object() {
                    fields.insert(
                        path.clone(),
                        FieldOverride {
                            unit: obj
                                .get("unit")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            unit_status: obj
                                .get("unitStatus")
                                .and_then(JsonValue::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("unresolved-numeric")
                                .to_owned(),
                            unit_basis: obj
                                .get("unitBasis")
                                .and_then(JsonValue::as_str)
                                .filter(|s| !s.is_empty())
                                .unwrap_or("curated semantic audit")
                                .to_owned(),
                        },
                    );
                }
            }
        }

        let mut services = HashMap::new();
        if let Some(map) = services_root.get("services").and_then(JsonValue::as_object) {
            for (name, entry) in map {
                if let Some(obj) = entry.as_object() {
                    services.insert(
                        name.clone(),
                        ServiceOverride {
                            domain: obj
                                .get("domain")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            purpose: obj
                                .get("purpose")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            recommended_view: obj
                                .get("recommendedView")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            privacy: obj
                                .get("privacy")
                                .and_then(JsonValue::as_str)
                                .unwrap_or("")
                                .to_owned(),
                        },
                    );
                }
            }
        }

        let curated = CURATED_FIELD_UNITS.iter().copied().collect();

        Resources {
            field_version,
            service_version,
            schema_commit,
            schema_branch,
            fields,
            services,
            curated,
        }
    })
}

pub fn registry_versions() -> Map<String, JsonValue> {
    let mut map = Map::new();
    map.insert("catalogVersion".into(), json!(CATALOG_VERSION));
    map.insert("semanticVersion".into(), json!(SEMANTIC_VERSION));
    map.insert("statisticsVersion".into(), json!(STATISTICS_VERSION));
    map
}

pub fn registry_provenance() -> JsonValue {
    let res = resources();
    json!({
        "fieldResourceVersion": res.field_version,
        "serviceResourceVersion": res.service_version,
        "schemaCommit": res.schema_commit,
        "schemaBranch": res.schema_branch,
        "fieldOverrideCount": res.fields.len(),
        "serviceOverrideCount": res.services.len(),
    })
}

pub fn group_definitions() -> JsonValue {
    JsonValue::Array(
        GROUPS
            .iter()
            .map(|(key, label)| json!({ "key": key, "labelKey": label }))
            .collect(),
    )
}

pub fn statistics_policy_definitions() -> JsonValue {
    let entries: &[(&str, &[&str], &str)] = &[
        (
            "continuous-numeric",
            &[
                "count",
                "invalid",
                "missing",
                "min",
                "max",
                "mean",
                "time-weighted-mean",
                "rms",
                "stddev",
                "percentiles",
                "histogram",
                "delta",
                "rate",
            ],
            "minmax-envelope",
        ),
        (
            "numeric-list",
            &[
                "count",
                "invalid",
                "missing",
                "empty",
                "length",
                "min",
                "max",
                "mean",
                "time-weighted-mean",
                "rms",
                "stddev",
                "percentiles",
                "histogram",
            ],
            "minmax-envelope",
        ),
        (
            "sequence-numeric",
            &[
                "count",
                "invalid",
                "missing",
                "min",
                "max",
                "duplicates",
                "backwards",
                "delta",
            ],
            "state-transition-cap",
        ),
        (
            "unresolved-numeric",
            &[
                "count",
                "invalid",
                "missing",
                "min",
                "max",
                "mean",
                "stddev",
                "percentiles",
                "histogram",
            ],
            "minmax-envelope",
        ),
        (
            "exact-integer",
            &[
                "count",
                "invalid",
                "missing",
                "min",
                "max",
                "mean",
                "percentiles",
                "duplicates",
                "backwards",
                "max-step",
            ],
            "state-transition-cap",
        ),
        (
            "categorical-state",
            &[
                "count",
                "invalid",
                "missing",
                "distinct",
                "transitions",
                "state-duration",
            ],
            "state-transition-cap",
        ),
        (
            "text-transition",
            &[
                "count",
                "invalid",
                "missing",
                "distinct-safe",
                "transitions",
                "length",
            ],
            "state-transition-cap",
        ),
        (
            "list-summary",
            &[
                "count",
                "invalid",
                "missing",
                "empty",
                "length",
                "element-kind",
            ],
            "snapshot-only",
        ),
        (
            "binary-metadata",
            &["count", "invalid", "missing", "length", "distinct-safe"],
            "snapshot-only",
        ),
        (
            "event-marker",
            &["count", "invalid", "occurrence-time"],
            "event-marker",
        ),
        ("raw-metadata", &["count", "invalid", "missing"], "snapshot-only"),
    ];
    JsonValue::Array(
        entries
            .iter()
            .map(|(key, metrics, mode)| {
                json!({
                    "key": key,
                    "metrics": metrics,
                    "seriesMode": mode,
                    "supportsWindow": true,
                })
            })
            .collect(),
    )
}

fn group_label_key(group: &str) -> &'static str {
    GROUPS
        .iter()
        .find(|(key, _)| *key == group)
        .map(|(_, label)| *label)
        .unwrap_or("replay_group_raw")
}

fn domain_group(domain: &str) -> Option<&'static str> {
    match domain {
        "audio" | "feedback_audio" | "vehicle_bus" | "vehicle_bus_command" | "custom_reserved"
        | "user_input" | "legacy/deprecated" => Some("raw"),
        "control" | "control_command" | "control_event" | "control_output" | "control_state"
        | "debug_control" | "driver_assistance" | "feedback_marker" => Some("control"),
        "planning" | "planning_tool" => Some("planning"),
        "model" | "perception" | "perception_raw" | "driver_monitoring"
        | "driver_monitoring_model" => Some("perception"),
        "vehicle_state" | "vehicle_interface" | "vehicle_metadata" => Some("vehicle"),
        "carrot_navigation"
        | "carrot_navigation_media"
        | "navigation"
        | "navigation_legacy"
        | "navigation_media" => Some("navigation"),
        "location" | "location_raw" | "localization" | "gnss_diagnostic" => Some("location"),
        "device_sensor" | "calibration" => Some("sensors"),
        "camera_metadata" | "media" | "media_index" | "video_transport" => Some("camera"),
        "device_system" => Some("device"),
        "process_system" | "diagnostic_log" | "log_metadata" | "time_system" | "ui_debug" => {
            Some("diagnostics")
        }
        "stream_transport" | "stream_index" | "upload_system" => Some("connectivity"),
        _ => None,
    }
}

pub fn group_for_domain(domain: &str, service: &str) -> &'static str {
    let normalized = domain.trim().to_ascii_lowercase();
    if let Some(group) = domain_group(&normalized) {
        return group;
    }
    let name = service.to_ascii_lowercase();
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            (r"control|selfdrive|carcontrol", "control"),
            (r"plan|desire|trajectory", "planning"),
            (r"radar|model|lead|driverstate|monitoring", "perception"),
            (r"nav|map|route|carrot", "navigation"),
            (r"gps|gnss|ublox|location|position", "location"),
            (r"camera|encodeidx|thumbnail", "camera"),
            (r"sensor|gyro|accel|magnet|calibration", "sensors"),
            (r"wifi|network|upload|connect|ethernet", "connectivity"),
            (r"log|proc|manager|sentinel|clock|tombstone", "diagnostics"),
            (r"car|panda|vehicle|torque", "vehicle"),
            (r"device|thermal|power|peripheral", "device"),
        ]
        .into_iter()
        .map(|(pat, group)| (Regex::new(pat).expect("valid group regex"), group))
        .collect()
    });
    for (regex, group) in patterns {
        if regex.is_match(&name) {
            return group;
        }
    }
    "raw"
}

pub fn sequence_like(path: &str) -> bool {
    let leaf = path
        .to_ascii_lowercase()
        .replace("[]", "");
    let leaf = leaf.rsplit('.').next().unwrap_or("");
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(id|index|idx|sequence|counter|timestamp.*)$").expect("valid sequence regex")
    });
    re.is_match(leaf)
}

fn policy_key(capnp_type: &str, path: &str, unit_status: &str) -> &'static str {
    let normalized = capnp_type.to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "int64" | "uint64" | "list<int64>" | "list<uint64>"
    ) {
        return "exact-integer";
    }
    if normalized.starts_with("int")
        || normalized.starts_with("uint")
        || normalized.starts_with("float")
    {
        if sequence_like(path) {
            return "sequence-numeric";
        }
        if unit_status == "unresolved-numeric" {
            return "unresolved-numeric";
        }
        return if path.contains("[]") {
            "numeric-list"
        } else {
            "continuous-numeric"
        };
    }
    if matches!(normalized.as_str(), "bool" | "enum") {
        return "categorical-state";
    }
    if normalized == "text" {
        return "text-transition";
    }
    if normalized == "data" {
        return "binary-metadata";
    }
    if normalized.starts_with("list<") || path.contains("[]") {
        return "list-summary";
    }
    if normalized == "marker" {
        return "event-marker";
    }
    "raw-metadata"
}

fn recommended_view(policy: &str, unit_status: &str) -> &'static str {
    match policy {
        "continuous-numeric" => {
            if unit_status != "unresolved-numeric" {
                "graph"
            } else {
                "numeric-audit"
            }
        }
        "numeric-list" => "graph",
        "sequence-numeric" | "exact-integer" => "exact-values",
        "unresolved-numeric" => "numeric-audit",
        "categorical-state" => "state-band",
        "text-transition" => "text-transitions",
        "binary-metadata" => "binary-metadata",
        "event-marker" => "event-marker",
        "list-summary" => "list-snapshot",
        _ => "raw",
    }
}

fn display_precision(unit: &str, policy: &str) -> Option<i64> {
    if !matches!(
        policy,
        "continuous-numeric" | "numeric-list" | "unresolved-numeric"
    ) {
        return None;
    }
    if matches!(unit, "%" | "count" | "count/code" | "boolean" | "categorical") {
        return Some(0);
    }
    if matches!(unit, "deg" | "km/h" | "m" | "s" | "ms") {
        return Some(1);
    }
    Some(2)
}

pub fn service_semantics(service: &str) -> ServiceSemantics {
    let res = resources();
    if let Some(ov) = res.services.get(service) {
        let group = group_for_domain(&ov.domain, service);
        ServiceSemantics {
            group,
            group_label_key: group_label_key(group),
            domain: if ov.domain.is_empty() {
                "unclassified".into()
            } else {
                ov.domain.clone()
            },
            purpose: ov.purpose.clone(),
            recommended_view: if ov.recommended_view.is_empty() {
                "raw/advanced".into()
            } else {
                ov.recommended_view.clone()
            },
            privacy: if ov.privacy.is_empty() {
                "unknown".into()
            } else {
                ov.privacy.clone()
            },
            source: "curated-service-audit",
        }
    } else {
        let group = group_for_domain("", service);
        ServiceSemantics {
            group,
            group_label_key: group_label_key(group),
            domain: "unclassified".into(),
            purpose: String::new(),
            recommended_view: "raw/advanced".into(),
            privacy: "unknown".into(),
            source: "inferred-service-name",
        }
    }
}

fn inferred_unit(path: &str, capnp_type: &str) -> (String, String, String) {
    let leaf = path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .replace("[]", "")
        .to_ascii_lowercase();
    const SUFFIXES: &[(&str, &str)] = &[
        ("monotimenanos", "ns"),
        ("timestampnanos", "ns"),
        ("timenanos", "ns"),
        ("timestampmillis", "ms"),
        ("timemillis", "ms"),
        ("distancem", "m"),
        ("headingdeg", "deg"),
        ("bearingdeg", "deg"),
        ("speedkph", "km/h"),
        ("limitkph", "km/h"),
        ("timesec", "s"),
        ("durationsec", "s"),
        ("latencyms", "ms"),
        ("lagms", "ms"),
    ];
    for (suffix, unit) in SUFFIXES {
        if leaf.ends_with(suffix) {
            return (
                (*unit).into(),
                "inferred-name".into(),
                format!("field suffix {suffix}"),
            );
        }
    }
    let normalized = capnp_type.to_ascii_lowercase();
    if normalized == "bool" {
        return (
            "boolean".into(),
            "not-applicable".into(),
            "Cap'n Proto bool".into(),
        );
    }
    if normalized == "enum" {
        return (
            "categorical".into(),
            "not-applicable".into(),
            "Cap'n Proto enum".into(),
        );
    }
    if matches!(normalized.as_str(), "text" | "data" | "void" | "marker")
        || normalized.starts_with("list<")
    {
        return (
            String::new(),
            "not-applicable".into(),
            format!("Cap'n Proto {capnp_type}"),
        );
    }
    static CODE_RE: OnceLock<Regex> = OnceLock::new();
    let code_re = CODE_RE.get_or_init(|| {
        Regex::new(r"(id|index|idx|sequence|count|counter|version|status|flags?|type|code|mode|source)$")
            .expect("valid code regex")
    });
    if code_re.is_match(&leaf) {
        return (
            "count/code".into(),
            "not-applicable".into(),
            "identifier/count/code field name".into(),
        );
    }
    static RATIO_RE: OnceLock<Regex> = OnceLock::new();
    let ratio_re = RATIO_RE.get_or_init(|| {
        Regex::new(r"(prob|probability|confidence|ratio|factor|progress|percent|pct)$")
            .expect("valid ratio regex")
    });
    if ratio_re.is_match(&leaf) {
        return (
            "ratio".into(),
            "inferred-dimensionless".into(),
            "dimensionless field name".into(),
        );
    }
    if normalized.starts_with("int")
        || normalized.starts_with("uint")
        || normalized.starts_with("float")
    {
        return (
            String::new(),
            "unresolved-numeric".into(),
            "unit not verified".into(),
        );
    }
    (
        String::new(),
        "not-applicable".into(),
        "non-numeric field".into(),
    )
}

fn privacy(service: &str, path: &str, service_meta: &ServiceSemantics) -> String {
    let value = format!("{service}.{path}").to_ascii_lowercase();
    if value.contains("driver") || value.contains("face") {
        return "biometric-camera".into();
    }
    if [
        "latitude",
        "longitude",
        "navroute",
        "polyline",
        "roadname",
        "navipaths",
    ]
    .iter()
    .any(|token| value.contains(token))
    {
        return "route-location".into();
    }
    if matches!(service, "can" | "sendcan" | "pandaStates") {
        return "vehicle-bus".into();
    }
    if matches!(service, "rawAudioData" | "audioFeedback" | "soundPressure") {
        return "audio".into();
    }
    if matches!(
        service,
        "logMessage" | "errorLogMessage" | "androidLog" | "procLog"
    ) {
        return "potential-sensitive-text".into();
    }
    let leaf = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if matches!(leaf.as_str(), "dat" | "data" | "payload" | "raw") || leaf.ends_with("data") {
        return "potential-sensitive-binary".into();
    }
    let service_privacy = service_meta.privacy.to_ascii_lowercase().replace('_', "-");
    match service_privacy.as_str() {
        "location" | "route-location" => "route-location".into(),
        "camera-driver" | "biometric" | "biometric-camera" => "biometric-camera".into(),
        p if p.starts_with("audio") => "audio".into(),
        "vehicle-identifier" => "vehicle-identifier".into(),
        "potential-sensitive-text" => "potential-sensitive-text".into(),
        "vehicle-bus" | "camera" | "device-process" | "device-network" | "user-input"
        | "driving" | "low" => service_privacy,
        _ if service_meta.group == "location" => "route-location".into(),
        _ => "driving".into(),
    }
}

pub fn field_semantics(service: &str, path: &str, capnp_type: &str) -> FieldSemantics {
    let res = resources();
    let normalized_type = capnp_type.to_ascii_lowercase();
    let numeric_type = normalized_type.starts_with("int")
        || normalized_type.starts_with("uint")
        || normalized_type.starts_with("float");
    let (unit, unit_status, unit_basis, source) = if numeric_type {
        if let Some(&curated) = res.curated.get(path) {
            (
                curated.to_owned(),
                "verified-source".to_owned(),
                "code-reviewed schema comment or openpilot convention".to_owned(),
                "curated-code-review",
            )
        } else if let Some(ov) = res.fields.get(path) {
            (
                ov.unit.clone(),
                ov.unit_status.clone(),
                ov.unit_basis.clone(),
                "curated-field-audit",
            )
        } else {
            let (u, st, bs) = inferred_unit(path, capnp_type);
            (u, st, bs, "runtime-schema-inference")
        }
    } else {
        let (u, st, bs) = inferred_unit(path, capnp_type);
        (u, st, bs, "runtime-schema-inference")
    };
    let policy = policy_key(capnp_type, path, &unit_status);
    let service_meta = service_semantics(service);
    let priv_label = privacy(service, path, &service_meta);
    let rec_view = recommended_view(policy, &unit_status);
    let precision = display_precision(&unit, policy);
    FieldSemantics {
        group: service_meta.group,
        unit,
        unit_status,
        unit_basis,
        privacy: priv_label,
        recommended_view: rec_view,
        statistics_policy: policy,
        sequence_like: sequence_like(path),
        display_precision: precision,
        source,
    }
}
