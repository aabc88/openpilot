//! D-Bus ModemManager1/QMI modem state queries for comma 3 (`tici`).
//! Source: openpilot/system/hardware/tici/hardware.py (`_get_qmi_modem_state`).
use crate::{io::read_integer, Commands, Error, JsonValue, JsonView, Number};
use std::{
    ffi::{OsStr, OsString},
    path::Path,
    time::Duration,
};

const SERVICE: &str = "org.freedesktop.ModemManager1";
const MANAGER_PATH: &str = "/org/freedesktop/ModemManager1";
const OBJECT_MANAGER_INTERFACE: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const MODEM_INTERFACE: &str = "org.freedesktop.ModemManager1.Modem";
const MODEM_3GPP_INTERFACE: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
const SIM_INTERFACE: &str = "org.freedesktop.ModemManager1.Sim";
const BUSCTL_TIMEOUT_ARG: &str = "--timeout=500ms";
const BUSCTL_PROCESS_TIMEOUT: Duration = Duration::from_millis(1500);

pub trait QmiBus {
    fn managed_objects_json(&self) -> Result<String, Error>;
    fn sim_properties_json(&self, sim_path: &str) -> Result<String, Error>;
}

pub struct BusctlQmiBus<'a, C: Commands> {
    commands: &'a C,
}

impl<'a, C: Commands> BusctlQmiBus<'a, C> {
    pub fn new(commands: &'a C) -> Self {
        Self { commands }
    }
}

impl<C: Commands> QmiBus for BusctlQmiBus<'_, C> {
    fn managed_objects_json(&self) -> Result<String, Error> {
        let args = [
            OsString::from("--system"),
            OsString::from(BUSCTL_TIMEOUT_ARG),
            OsString::from("--json=short"),
            OsString::from("call"),
            OsString::from(SERVICE),
            OsString::from(MANAGER_PATH),
            OsString::from(OBJECT_MANAGER_INTERFACE),
            OsString::from("GetManagedObjects"),
        ];
        self.commands
            .output_quiet_timeout(OsStr::new("busctl"), &args, BUSCTL_PROCESS_TIMEOUT)
    }

    fn sim_properties_json(&self, sim_path: &str) -> Result<String, Error> {
        if !is_valid_sim_path(sim_path) {
            return Err(Error::Value("invalid D-Bus SIM object path"));
        }
        let args = [
            OsString::from("--system"),
            OsString::from(BUSCTL_TIMEOUT_ARG),
            OsString::from("--json=short"),
            OsString::from("call"),
            OsString::from(SERVICE),
            OsString::from(sim_path),
            OsString::from(PROPERTIES_INTERFACE),
            OsString::from("GetAll"),
            OsString::from("s"),
            OsString::from(SIM_INTERFACE),
        ];
        self.commands
            .output_quiet_timeout(OsStr::new("busctl"), &args, BUSCTL_PROCESS_TIMEOUT)
    }
}

pub fn query_modem_state<C: Commands>(
    commands: &C,
    wwan_stats_dir: &Path,
) -> Result<JsonValue, Error> {
    query_modem_state_with_bus(&BusctlQmiBus::new(commands), wwan_stats_dir)
}

pub fn query_modem_state_with_bus(
    bus: &impl QmiBus,
    wwan_stats_dir: &Path,
) -> Result<JsonValue, Error> {
    let objects_value = match bus
        .managed_objects_json()
        .and_then(|raw| parse_busctl_dict(&raw))
    {
        Ok(value) => value,
        Err(_) => return Ok(JsonValue::parse("{}")?),
    };

    let JsonView::Object(objects) = objects_value.view() else {
        return Ok(JsonValue::parse("{}")?);
    };
    let Some((_, modem)) = objects
        .into_iter()
        .find(|(_, interfaces)| interfaces.get(MODEM_INTERFACE).is_some_and(|v| v.is_object()))
    else {
        return Ok(JsonValue::parse("{}")?);
    };
    let Some(props) = modem.get(MODEM_INTERFACE) else {
        return Ok(JsonValue::parse("{}")?);
    };
    let cellular = modem
        .get(MODEM_3GPP_INTERFACE)
        .filter(JsonValue::is_object);

    let sim_path = match prop(&props, "Sim") {
        None => "/".to_owned(),
        Some(value) => value.to_utf8().unwrap_or_default(),
    };
    let state = prop_i64(&props, "State", 0);
    let access = prop_i64(&props, "AccessTechnologies", 0);
    let network_type = access_network_type(access);
    let operator = cellular
        .as_ref()
        .map(|cell| prop_string(cell, "OperatorName"))
        .unwrap_or_default();
    let signal_quality = prop(&props, "SignalQuality")
        .and_then(|value| match value.view() {
            JsonView::Array(items) => items
                .first()
                .and_then(|first| json_as_i64(&unwrap_variant(first))),
            _ => None,
        })
        .unwrap_or(0);
    let imei = prop_string(&props, "EquipmentIdentifier");
    let modem_version = prop_string(&props, "Revision");

    let mut sim_state = "ABSENT";
    let mut iccid = None;
    let mut mcc_mnc = None;
    if sim_path != "/" {
        sim_state = unlock_required_name(prop_i64(&props, "UnlockRequired", 0));
        if is_valid_sim_path(&sim_path) {
            match bus
                .sim_properties_json(&sim_path)
                .and_then(|raw| parse_busctl_dict(&raw))
            {
                Ok(sim_props) => {
                    iccid = Some(prop_string(&sim_props, "SimIdentifier"));
                    mcc_mnc = Some(prop_string(&sim_props, "OperatorIdentifier"));
                }
                Err(_) => {
                    sim_state = "UNKNOWN";
                }
            }
        } else {
            sim_state = "UNKNOWN";
        }
    }

    let mut fields: Vec<(&str, JsonValue)> = vec![
        (
            "connected",
            JsonValue::parse(if state == 11 { "true" } else { "false" })?,
        ),
        ("state", JsonValue::text(modem_state_name(state))),
        ("network_type", JsonValue::text(network_type)),
        ("operator", JsonValue::text(&operator)),
        (
            "signal_quality",
            JsonValue::parse(&signal_quality.to_string())?,
        ),
        ("imei", JsonValue::text(&imei)),
        ("modem_version", JsonValue::text(&modem_version)),
        ("sim_state", JsonValue::text(sim_state)),
    ];
    if let Some(iccid) = iccid {
        fields.push(("iccid", JsonValue::text(&iccid)));
    }
    if let Some(mcc_mnc) = mcc_mnc {
        fields.push(("mcc_mnc", JsonValue::text(&mcc_mnc)));
    }
    for counter in ["tx_bytes", "rx_bytes"] {
        if let Ok(value) = read_integer(&wwan_stats_dir.join(counter)) {
            fields.push((counter, Number::Integer(value).to_json()?));
        }
    }
    json_object(&fields)
}

fn is_valid_sim_path(path: &str) -> bool {
    path.starts_with('/') && path != "/" && !path.contains('\0')
}

fn parse_busctl_dict(raw: &str) -> Result<JsonValue, Error> {
    let root = JsonValue::parse(raw)?;
    let data = root
        .get("data")
        .ok_or(Error::Value("busctl JSON missing data field"))?;
    let JsonView::Array(items) = data.view() else {
        return Err(Error::Value("busctl JSON data field must be an array"));
    };
    let Some(first) = items.into_iter().next() else {
        return Err(Error::Value("busctl JSON data array is empty"));
    };
    if !first.is_object() {
        return Err(Error::Value(
            "busctl JSON first return value must be an object",
        ));
    }
    Ok(first)
}

/// Unwrap a `busctl --json=short` D-Bus variant `{"type": "...", "data": ...}`.
fn unwrap_variant(value: &JsonValue) -> JsonValue {
    if let JsonView::Object(entries) = value.view() {
        if entries.len() == 2 {
            if let (Some(ty), Some(data)) = (value.get("type"), value.get("data")) {
                if matches!(ty.view(), JsonView::Text(_)) {
                    return data;
                }
            }
        }
    }
    value.clone()
}

fn prop(props: &JsonValue, key: &str) -> Option<JsonValue> {
    props.get(key).map(|value| unwrap_variant(&value))
}

fn json_as_i64(value: &JsonValue) -> Option<i64> {
    match value.view() {
        JsonView::Integer(text) => text.parse::<i64>().ok(),
        JsonView::Bool(flag) => Some(i64::from(flag)),
        JsonView::Float(number) if number.is_finite() => Some(number as i64),
        _ => None,
    }
}

fn prop_i64(props: &JsonValue, key: &str, default: i64) -> i64 {
    prop(props, key)
        .as_ref()
        .and_then(json_as_i64)
        .unwrap_or(default)
}

fn prop_string(props: &JsonValue, key: &str) -> String {
    match prop(props, key) {
        Some(value) => match value.view() {
            JsonView::Text(_) => value.to_utf8().unwrap_or_default(),
            JsonView::Integer(text) => text.to_owned(),
            JsonView::Bool(flag) => if flag { "True" } else { "False" }.to_owned(),
            JsonView::Float(number) => number.to_string(),
            JsonView::Null | JsonView::Array(_) | JsonView::Object(_) => String::new(),
        },
        None => String::new(),
    }
}

fn modem_state_name(state: i64) -> &'static str {
    match state {
        -1 => "FAILED",
        0 => "UNKNOWN",
        1 => "INITIALIZING",
        2 => "LOCKED",
        3 => "DISABLED",
        4 => "DISABLING",
        5 => "ENABLING",
        6 => "ENABLED",
        7 => "SEARCHING",
        8 => "REGISTERED",
        9 => "DISCONNECTING",
        10 => "CONNECTING",
        11 => "CONNECTED",
        _ => "UNKNOWN",
    }
}

fn access_network_type(access: i64) -> &'static str {
    if (access & (1 << 14)) != 0 {
        "lte"
    } else if (access & 0x3e0) != 0 {
        "utran"
    } else if (access & 0x1e) != 0 {
        "gsm"
    } else {
        ""
    }
}

fn unlock_required_name(unlock: i64) -> &'static str {
    match unlock {
        0 => "UNKNOWN",
        1 => "READY",
        2 => "SIM PIN",
        3 => "SIM PIN2",
        4 => "SIM PUK",
        5 => "SIM PUK2",
        _ => "LOCKED",
    }
}

fn json_object(fields: &[(&str, JsonValue)]) -> Result<JsonValue, Error> {
    let entries: Result<Vec<_>, Error> = fields
        .iter()
        .map(|(key, val)| {
            Ok(format!(
                "{}:{}",
                JsonValue::text(key).to_json()?,
                val.to_json()?
            ))
        })
        .collect();
    Ok(JsonValue::parse(&format!("{{{}}}", entries?.join(",")))?)
}

#[cfg(test)]
mod tests {
    use super::{
        query_modem_state, query_modem_state_with_bus, BusctlQmiBus, QmiBus, BUSCTL_PROCESS_TIMEOUT,
    };
    use crate::{Commands, Error, JsonView};
    use serde_json::json;
    use std::{
        cell::RefCell,
        ffi::{OsStr, OsString},
        fs,
        path::Path,
        time::Duration,
    };

    struct RecordedCall {
        program: String,
        args: Vec<String>,
        timeout: Duration,
    }

    struct MockCommands {
        responses: RefCell<Vec<Result<String, Error>>>,
        calls: RefCell<Vec<RecordedCall>>,
    }

    impl MockCommands {
        fn with_responses(responses: Vec<Result<String, Error>>) -> Self {
            Self {
                responses: RefCell::new(responses),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn calls(&self) -> std::cell::Ref<'_, Vec<RecordedCall>> {
            self.calls.borrow()
        }
    }

    impl Commands for MockCommands {
        fn output(&self, _program: &OsStr, _args: &[OsString]) -> Result<String, Error> {
            panic!("QMI queries must use output_quiet_timeout, not output");
        }

        fn output_quiet_timeout(
            &self,
            program: &OsStr,
            args: &[OsString],
            timeout: Duration,
        ) -> Result<String, Error> {
            self.calls.borrow_mut().push(RecordedCall {
                program: program.to_string_lossy().into_owned(),
                args: args
                    .iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect(),
                timeout,
            });
            self.responses
                .borrow_mut()
                .remove(0)
        }
    }

    struct MockBus {
        managed: RefCell<Result<String, Error>>,
        sim: RefCell<Option<Result<String, Error>>>,
        sim_paths: RefCell<Vec<String>>,
    }

    impl MockBus {
        fn new(managed: Result<String, Error>, sim: Result<String, Error>) -> Self {
            Self {
                managed: RefCell::new(managed),
                sim: RefCell::new(Some(sim)),
                sim_paths: RefCell::new(Vec::new()),
            }
        }
    }

    impl QmiBus for MockBus {
        fn managed_objects_json(&self) -> Result<String, Error> {
            match &*self.managed.borrow() {
                Ok(text) => Ok(text.clone()),
                Err(_) => Err(Error::Timeout),
            }
        }

        fn sim_properties_json(&self, sim_path: &str) -> Result<String, Error> {
            self.sim_paths.borrow_mut().push(sim_path.to_owned());
            self.sim
                .borrow_mut()
                .take()
                .unwrap_or(Err(Error::Timeout))
        }
    }

    fn managed_json(state: i64, access: i64, sim: &str, unlock: i64) -> String {
        json!({
            "type": "a{oa{sa{sv}}}",
            "data": [{
                "/org/freedesktop/ModemManager1/Other/0": {
                    "org.freedesktop.ModemManager1.Other": {}
                },
                "/org/freedesktop/ModemManager1/Modem/0": {
                    "org.freedesktop.ModemManager1.Modem": {
                        "State": {"type": "i", "data": state},
                        "AccessTechnologies": {"type": "u", "data": access},
                        "Sim": {"type": "o", "data": sim},
                        "UnlockRequired": {"type": "u", "data": unlock},
                        "SignalQuality": {"type": "(ub)", "data": [72, true]},
                        "EquipmentIdentifier": {"type": "s", "data": "test-imei"},
                        "Revision": {"type": "s", "data": "test-version"}
                    },
                    "org.freedesktop.ModemManager1.Modem.Modem3gpp": {
                        "OperatorName": {"type": "s", "data": "test-carrier"}
                    }
                }
            }]
        })
        .to_string()
    }

    fn sim_json(iccid: &str, mcc_mnc: &str) -> String {
        json!({
            "type": "a{sv}",
            "data": [{
                "SimIdentifier": {"type": "s", "data": iccid},
                "OperatorIdentifier": {"type": "s", "data": mcc_mnc}
            }]
        })
        .to_string()
    }

    #[test]
    fn modemmanager_states_cover_all_13_known_values_and_unknown_fallbacks() {
        let stats_dir = tempfile::tempdir().unwrap();
        fs::write(stats_dir.path().join("tx_bytes"), "1234\n").unwrap();
        fs::write(stats_dir.path().join("rx_bytes"), "5678\n").unwrap();

        let cases = [
            (-1, "FAILED"),
            (0, "UNKNOWN"),
            (1, "INITIALIZING"),
            (2, "LOCKED"),
            (3, "DISABLED"),
            (4, "DISABLING"),
            (5, "ENABLING"),
            (6, "ENABLED"),
            (7, "SEARCHING"),
            (8, "REGISTERED"),
            (9, "DISCONNECTING"),
            (10, "CONNECTING"),
            (11, "CONNECTED"),
            (-2, "UNKNOWN"),
            (12, "UNKNOWN"),
            (99, "UNKNOWN"),
        ];
        for (code, expected_name) in cases {
            let bus = MockBus::new(
                Ok(managed_json(code, 1 << 14, "/sim/0", 1)),
                Ok(sim_json("test-iccid", "45005")),
            );
            let result = query_modem_state_with_bus(&bus, stats_dir.path()).unwrap();
            assert_eq!(
                result.get("state").unwrap().to_utf8().as_deref(),
                Some(expected_name),
                "state {code}"
            );
            assert!(
                matches!(result.get("connected").unwrap().view(), JsonView::Bool(b) if b == (code == 11)),
                "connected for state {code}"
            );
            assert_eq!(
                result.get("operator").unwrap().to_utf8().as_deref(),
                Some("test-carrier")
            );
            assert!(matches!(
                result.get("signal_quality").unwrap().view(),
                JsonView::Integer("72")
            ));
            assert_eq!(
                result.get("imei").unwrap().to_utf8().as_deref(),
                Some("test-imei")
            );
            assert_eq!(
                result.get("modem_version").unwrap().to_utf8().as_deref(),
                Some("test-version")
            );
            assert!(matches!(
                result.get("tx_bytes").unwrap().view(),
                JsonView::Integer("1234")
            ));
            assert!(matches!(
                result.get("rx_bytes").unwrap().view(),
                JsonView::Integer("5678")
            ));
        }
    }

    #[test]
    fn access_technologies_bitmasks_and_precedence() {
        let missing = Path::new("/nonexistent/wwan_stats");
        let cases = [
            (1 << 14, "lte"),
            ((1 << 14) | 0x3e0 | 0x1e, "lte"),
            (1 << 5, "utran"),
            (1 << 9, "utran"),
            (0x3e0, "utran"),
            ((1 << 5) | (1 << 1), "utran"),
            (1 << 1, "gsm"),
            (1 << 4, "gsm"),
            (0x1e, "gsm"),
            (0, ""),
            (1 << 0, ""),
            (1 << 15, ""),
        ];
        for (access, expected) in cases {
            let bus = MockBus::new(Ok(managed_json(11, access, "/", 0)), Ok(String::new()));
            let result = query_modem_state_with_bus(&bus, missing).unwrap();
            assert_eq!(
                result.get("network_type").unwrap().to_utf8().as_deref(),
                Some(expected),
                "access={access:#x}"
            );
        }
    }

    #[test]
    fn sim_lock_states_properties_and_busctl_invocation_contract() {
        let missing = Path::new("/nonexistent/wwan_stats");
        let cases = [
            (0, "UNKNOWN"),
            (1, "READY"),
            (2, "SIM PIN"),
            (3, "SIM PIN2"),
            (4, "SIM PUK"),
            (5, "SIM PUK2"),
            (6, "LOCKED"),
            (99, "LOCKED"),
            (-1, "LOCKED"),
        ];
        for (lock, expected) in cases {
            let commands = MockCommands::with_responses(vec![
                Ok(managed_json(
                    11,
                    1 << 14,
                    "/org/freedesktop/ModemManager1/SIM/0",
                    lock,
                )),
                Ok(sim_json("test-iccid", "45005")),
            ]);
            let result = query_modem_state(&commands, missing).unwrap();
            assert_eq!(
                result.get("sim_state").unwrap().to_utf8().as_deref(),
                Some(expected),
                "unlock={lock}"
            );
            assert_eq!(
                result.get("iccid").unwrap().to_utf8().as_deref(),
                Some("test-iccid")
            );
            assert_eq!(
                result.get("mcc_mnc").unwrap().to_utf8().as_deref(),
                Some("45005")
            );

            let calls = commands.calls();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].program, "busctl");
            assert_eq!(calls[0].timeout, BUSCTL_PROCESS_TIMEOUT);
            assert_eq!(
                calls[0].args,
                vec![
                    "--system",
                    "--timeout=500ms",
                    "--json=short",
                    "call",
                    "org.freedesktop.ModemManager1",
                    "/org/freedesktop/ModemManager1",
                    "org.freedesktop.DBus.ObjectManager",
                    "GetManagedObjects",
                ]
            );
            assert_eq!(calls[1].program, "busctl");
            assert_eq!(calls[1].timeout, BUSCTL_PROCESS_TIMEOUT);
            assert_eq!(
                calls[1].args,
                vec![
                    "--system",
                    "--timeout=500ms",
                    "--json=short",
                    "call",
                    "org.freedesktop.ModemManager1",
                    "/org/freedesktop/ModemManager1/SIM/0",
                    "org.freedesktop.DBus.Properties",
                    "GetAll",
                    "s",
                    "org.freedesktop.ModemManager1.Sim",
                ]
            );
        }
    }

    #[test]
    fn sim_absent_disappearance_and_malformed_paths() {
        let missing = Path::new("/nonexistent/wwan_stats");

        // SIM absent ("/") skips GetAll and omits iccid/mcc_mnc.
        let absent_bus = MockBus::new(Ok(managed_json(11, 1 << 14, "/", 1)), Ok(String::new()));
        let absent = query_modem_state_with_bus(&absent_bus, missing).unwrap();
        assert_eq!(
            absent.get("sim_state").unwrap().to_utf8().as_deref(),
            Some("ABSENT")
        );
        assert!(absent.get("iccid").is_none());
        assert!(absent.get("mcc_mnc").is_none());
        assert!(absent_bus.sim_paths.borrow().is_empty());

        // SIM disappears during GetAll -> sim_state overwritten to UNKNOWN, modem fields preserved.
        let gone_bus = MockBus::new(
            Ok(managed_json(11, 1 << 14, "/sim/0", 1)),
            Err(Error::Timeout),
        );
        let gone = query_modem_state_with_bus(&gone_bus, missing).unwrap();
        assert_eq!(
            gone.get("sim_state").unwrap().to_utf8().as_deref(),
            Some("UNKNOWN")
        );
        assert!(gone.get("iccid").is_none());
        assert!(gone.get("mcc_mnc").is_none());
        assert_eq!(
            gone.get("state").unwrap().to_utf8().as_deref(),
            Some("CONNECTED")
        );
        assert_eq!(*gone_bus.sim_paths.borrow(), vec!["/sim/0"]);

        // Malformed SIM JSON from GetAll -> sim_state UNKNOWN, no iccid/mcc_mnc.
        let bad_sim_json = MockBus::new(
            Ok(managed_json(11, 1 << 14, "/sim/0", 1)),
            Ok("{not-json".into()),
        );
        let bad_sim = query_modem_state_with_bus(&bad_sim_json, missing).unwrap();
        assert_eq!(
            bad_sim.get("sim_state").unwrap().to_utf8().as_deref(),
            Some("UNKNOWN")
        );
        assert!(bad_sim.get("iccid").is_none());
        assert!(bad_sim.get("mcc_mnc").is_none());

        // Malformed SIM paths are rejected without calling busctl or GetAll.
        for malformed in ["relative/sim", "", "--option", "/sim/\0bad"] {
            let commands =
                MockCommands::with_responses(vec![Ok(managed_json(11, 1 << 14, malformed, 1))]);
            let result = query_modem_state(&commands, missing).unwrap();
            assert_eq!(
                result.get("sim_state").unwrap().to_utf8().as_deref(),
                Some("UNKNOWN"),
                "malformed sim_path={malformed:?}"
            );
            assert!(result.get("iccid").is_none());
            assert!(result.get("mcc_mnc").is_none());
            assert_eq!(commands.calls().len(), 1, "must not spawn busctl for malformed path");
        }

        // Direct BusctlQmiBus::sim_properties_json validation rejects invalid paths.
        for invalid in ["/", "", "relative/path", "--system", "/bad\0path"] {
            let commands = MockCommands::with_responses(vec![]);
            let bus = BusctlQmiBus::new(&commands);
            assert!(matches!(
                bus.sim_properties_json(invalid),
                Err(Error::Value(_))
            ));
            assert!(commands.calls().is_empty());
        }
    }

    #[test]
    fn bus_and_parse_errors_return_empty_object() {
        let missing = Path::new("/nonexistent/wwan_stats");
        let failure_inputs: Vec<Result<String, Error>> = vec![
            Err(Error::Timeout),
            Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "busctl not found",
            ))),
            Ok("{invalid json".into()),
            Ok("{}".into()),
            Ok(r#"{"type":"a{oa{sa{sv}}}","data":[]}"#.into()),
            Ok(r#"{"type":"a{oa{sa{sv}}}","data":[123]}"#.into()),
            Ok(r#"{"type":"a{oa{sa{sv}}}","data":[{}]}"#.into()),
            Ok(json!({
                "type": "a{oa{sa{sv}}}",
                "data": [{
                    "/org/freedesktop/ModemManager1/Other/0": {
                        "org.freedesktop.ModemManager1.Other": {}
                    }
                }]
            })
            .to_string()),
        ];
        for input in failure_inputs {
            let commands = MockCommands::with_responses(vec![input]);
            let result = query_modem_state(&commands, missing).unwrap();
            assert_eq!(result.to_json().unwrap(), "{}");
        }
    }

    #[test]
    fn missing_optional_fields_and_partial_wwan_stats() {
        let stats_dir = tempfile::tempdir().unwrap();
        let minimal = json!({
            "type": "a{oa{sa{sv}}}",
            "data": [{
                "/org/freedesktop/ModemManager1/Modem/0": {
                    "org.freedesktop.ModemManager1.Modem": {}
                }
            }]
        })
        .to_string();

        // Missing stats files are omitted cleanly.
        let bus = MockBus::new(Ok(minimal.clone()), Ok(String::new()));
        let result = query_modem_state_with_bus(&bus, stats_dir.path()).unwrap();
        assert!(matches!(
            result.get("connected").unwrap().view(),
            JsonView::Bool(false)
        ));
        assert_eq!(
            result.get("state").unwrap().to_utf8().as_deref(),
            Some("UNKNOWN")
        );
        assert_eq!(
            result.get("network_type").unwrap().to_utf8().as_deref(),
            Some("")
        );
        assert_eq!(
            result.get("operator").unwrap().to_utf8().as_deref(),
            Some("")
        );
        assert!(matches!(
            result.get("signal_quality").unwrap().view(),
            JsonView::Integer("0")
        ));
        assert_eq!(result.get("imei").unwrap().to_utf8().as_deref(), Some(""));
        assert_eq!(
            result.get("modem_version").unwrap().to_utf8().as_deref(),
            Some("")
        );
        assert_eq!(
            result.get("sim_state").unwrap().to_utf8().as_deref(),
            Some("ABSENT")
        );
        assert!(result.get("iccid").is_none());
        assert!(result.get("mcc_mnc").is_none());
        assert!(result.get("tx_bytes").is_none());
        assert!(result.get("rx_bytes").is_none());
        assert!(bus.sim_paths.borrow().is_empty());

        // Present tx_bytes is parsed; unreadable/missing rx_bytes is ignored.
        fs::write(stats_dir.path().join("tx_bytes"), "42\n").unwrap();
        fs::write(stats_dir.path().join("rx_bytes"), "not-a-number\n").unwrap();
        let bus = MockBus::new(Ok(minimal), Ok(String::new()));
        let partial = query_modem_state_with_bus(&bus, stats_dir.path()).unwrap();
        assert!(matches!(
            partial.get("tx_bytes").unwrap().view(),
            JsonView::Integer("42")
        ));
        assert!(partial.get("rx_bytes").is_none());
    }
}
