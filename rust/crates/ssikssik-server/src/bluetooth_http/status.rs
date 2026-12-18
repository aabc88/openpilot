use super::{bad, Failure, Service, Value};
use crate::json_fields::set;

pub(super) async fn status(service: &Service) -> Result<Value, Failure> {
    let required = service.support.image_required;
    let radio = !required && service.radio_enabled().await?;
    let obd = service.obd_address();
    let actions = [
        "none",
        "accelCruise",
        "decelCruise",
        "gapAdjustCruise",
        "lfaButton",
        "cancel",
        "accelCruiseLong",
        "decelCruiseLong",
        "gapAdjustCruiseLong",
        "lfaButtonLong",
        "cancelLong",
        "laneLeft",
        "laneRight",
        "blinkerLeft",
        "blinkerRight",
        "paddleDecel",
        "carrotCruise",
        "hazard",
        "hazardFast",
    ];
    let defaults = [
        ("up", "accelCruise"),
        ("down", "decelCruise"),
        ("left", "laneLeft"),
        ("right", "laneRight"),
        ("center", "paddleDecel"),
        ("1", "gapAdjustCruise"),
        ("2", "none"),
    ];
    let mut result = Value::object([
        ("runtime", service.runtime()?),
        ("config", super::value(&service.settings())?),
        (
            "actions",
            Value::Array(actions.into_iter().map(Value::text).collect()),
        ),
        (
            "defaults",
            Value::Object(
                defaults
                    .into_iter()
                    .map(|(key, value)| (key.chars().map(u32::from).collect(), Value::text(value)))
                    .collect(),
            ),
        ),
        ("imageRequired", Value::Bool(required)),
        (
            "bt2Status",
            service
                .support
                .bt2_status()
                .map(Value::text)
                .unwrap_or(Value::Null),
        ),
        ("radioEnabled", Value::Bool(radio)),
        (
            "obd",
            Value::object([(
                "address",
                Value::text(obd.as_ref().map_or("", |a| a.as_str())),
            )]),
        ),
    ]);
    if let Some(b1) = &service.b1 {
        // Never copy a nested or malformed enrollment field into the response.
        let address = std::fs::read(service.config.with_file_name("b1-monitor.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|record| {
                openpilot_bluetooth::Address::parse(record["address"].as_str()?).ok()
            });
        let text =
            |slot: &std::sync::Mutex<String>| slot.lock().map(|s| s.clone()).unwrap_or_default();
        set(
            &mut result,
            "b1",
            super::value(&serde_json::json!({"address": address,
                "state": text(&b1.state), "firmware": text(&b1.firmware)}))?,
        )?;
    }
    if !radio {
        set(&mut result, "available", Value::Bool(false))?;
        set(&mut result, "devices", Value::Array(Vec::new()))?;
        set(&mut result, "adapters", Value::Array(Vec::new()))?;
        return Ok(result);
    }
    match service.snapshot().await {
        Ok(snapshot) => {
            if let Value::Object(fields) = super::value(&snapshot)? {
                for (key, value) in fields {
                    let Value::Object(result_fields) = &mut result else {
                        return Err(bad("status object required"));
                    };
                    crate::json_fields::insert(result_fields, key, value);
                }
            }
            set(&mut result, "available", Value::Bool(true))?;
        }
        Err(error) => {
            set(&mut result, "available", Value::Bool(false))?;
            set(&mut result, "error", Value::text(&error.to_string()))?;
            set(&mut result, "devices", Value::Array(Vec::new()))?;
            set(&mut result, "adapters", Value::Array(Vec::new()))?;
        }
    }
    Ok(result)
}
