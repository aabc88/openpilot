use super::numeric::*;
use crate::{json::Value, Error};
use num_traits::ToPrimitive;

pub(super) fn guidance(snapshot: &Value, name: &str) -> Result<Value, Error> {
    let record = record(snapshot, name);
    let value = present_value(record);
    let point = dict(value.get("point"));
    Ok(Value::object([
        ("meta", meta(record)?),
        ("distanceM", integer0(value.get("distance_m"), 2_000_000)?),
        ("timeSec", integer0(value.get("time_sec"), 604_800)?),
        (
            "turnType",
            integer(value.get("turn_type"), -1, Some(-1), Some(100_000))?,
        ),
        ("roadName", text(value.get("road_name"), 96)?),
        ("mainText", text(value.get("main_text"), 160)?),
        ("nearDirection", text(value.get("near_direction"), 96)?),
        ("midDirection", text(value.get("mid_direction"), 96)?),
        ("farDirection", text(value.get("far_direction"), 96)?),
        (
            "pointValid",
            Value::Bool(
                !matches!(point.get("lat"), Value::Null)
                    && !matches!(point.get("lon"), Value::Null),
            ),
        ),
        (
            "latitude",
            Value::Float(finite(point.get("lat"), 0., Some(-90.), Some(90.))?),
        ),
        (
            "longitude",
            Value::Float(finite(point.get("lon"), 0., Some(-180.), Some(180.))?),
        ),
    ]))
}
fn int16_list(value: &Value) -> Result<Value, Error> {
    Ok(Value::Array(
        list(value)
            .iter()
            .take(16)
            .map(|value| integer(value, 0, Some(-32768), Some(32767)))
            .collect::<Result<_, _>>()?,
    ))
}
pub(super) fn lane(record: &Value, value: &Value) -> Result<Value, Error> {
    let lane = dict(value);
    // Do not turn a malformed JSON value (e.g. "false", 128.5) into a
    // visible, recommended lane through bool()/int() coercion.
    let flags_valid = (!lane.has("visible") || matches!(lane.get("visible"), Value::Bool(_)))
        && matches!(lane.get("count"), Value::Integer(_))
        && (!lane.has("distance_m") || matches!(lane.get("distance_m"), Value::Integer(_)))
        && ["turn_info", "available", "etc_info"].iter().all(|key| {
            list(lane.get(key))
                .iter()
                .take(16)
                .all(|item| matches!(item, Value::Integer(_)))
        });
    let road_category_valid = matches!(
        lane.get("road_category"),
        Value::Integer(number) if number.to_i64().is_some_and(|v| (0..=12).contains(&v))
    );
    Ok(Value::object([
        ("meta", meta(record)?),
        ("count", integer0(lane.get("count"), 16)?),
        ("distanceM", integer0(lane.get("distance_m"), 2_000_000)?),
        (
            "visible",
            Value::Bool(if lane.has("visible") {
                lane.get("visible").truth()
            } else {
                true
            }),
        ),
        ("lanePlay", Value::Bool(lane.get("lane_play").truth())),
        (
            "currentLane",
            integer(lane.get("current_lane"), -1, Some(-1), Some(16))?,
        ),
        (
            "turnCode",
            integer(lane.get("turn_code"), -1, Some(-1), Some(100_000))?,
        ),
        ("turnInfo", int16_list(lane.get("turn_info"))?),
        (
            "etcInfo",
            if flags_valid {
                int16_list(lane.get("etc_info"))?
            } else {
                Value::Array(Vec::new())
            },
        ),
        ("available", int16_list(lane.get("available"))?),
        (
            "guideLineColor",
            integer(lane.get("guide_line_color"), 0, Some(-32768), Some(32767))?,
        ),
        (
            "roadCategory",
            integer(lane.get("road_category"), 0, Some(-32768), Some(32767))?,
        ),
        ("roadCategoryValid", Value::Bool(road_category_valid)),
        (
            "voiceCode",
            integer(lane.get("voice_code"), 0, Some(-32768), Some(32767))?,
        ),
    ]))
}
pub(super) fn polyline(snapshot: &Value) -> Result<Value, Error> {
    let record = record(snapshot, "route");
    let value = present_value(record);
    let mut polyline = Vec::new();
    for point in list(value.get("polyline")).iter().take(256) {
        let point = dict(point);
        if matches!(point.get("lat"), Value::Null) || matches!(point.get("lon"), Value::Null) {
            continue;
        }
        polyline.push(Value::object([
            (
                "latitude",
                Value::Float(finite(point.get("lat"), 0., Some(-90.), Some(90.))?),
            ),
            (
                "longitude",
                Value::Float(finite(point.get("lon"), 0., Some(-180.), Some(180.))?),
            ),
        ]));
    }
    Ok(Value::Array(polyline))
}
pub(super) fn route(snapshot: &Value, polyline: Value) -> Result<Value, Error> {
    let record = record(snapshot, "route");
    let value = present_value(record);
    Ok(Value::object([
        ("meta", meta(record)?),
        (
            "remainingDistanceM",
            integer0(value.get("remain_distance_m"), 2_000_000)?,
        ),
        (
            "remainingTimeSec",
            integer0(value.get("remain_time_sec"), 604_800)?,
        ),
        (
            "movedDistanceM",
            integer0(value.get("moved_distance_m"), 2_000_000)?,
        ),
        (
            "movedTimeSec",
            integer0(value.get("moved_time_sec"), 604_800)?,
        ),
        (
            "totalDistanceM",
            integer0(value.get("total_distance_m"), 2_000_000)?,
        ),
        ("polyline", polyline),
    ]))
}

#[cfg(test)]
mod tests {
    use super::lane;
    use crate::json::Value;

    fn project_lane(json: &str) -> Value {
        let record = Value::parse(r#"{"present": true, "sequence": 1}"#).unwrap();
        let value = Value::parse(json).unwrap();
        lane(&record, &value).unwrap()
    }

    #[test]
    fn road_category_valid_accepts_strict_integers_0_to_12_only() {
        for valid in [0, 1, 6, 12] {
            let out = project_lane(&format!(r#"{{"road_category": {valid}}}"#));
            assert_eq!(out.get("roadCategory"), &Value::integer(valid));
            assert_eq!(out.get("roadCategoryValid"), &Value::Bool(true));
        }
        for invalid in [
            r#"{}"#,
            r#"{"road_category": null}"#,
            r#"{"road_category": -1}"#,
            r#"{"road_category": 13}"#,
            r#"{"road_category": 999999999999999999999999999999}"#,
            r#"{"road_category": true}"#,
            r#"{"road_category": false}"#,
            r#"{"road_category": 0.0}"#,
            r#"{"road_category": 1.0}"#,
            r#"{"road_category": "1"}"#,
        ] {
            let out = project_lane(invalid);
            assert_eq!(
                out.get("roadCategoryValid"),
                &Value::Bool(false),
                "input={invalid}"
            );
        }
    }

    #[test]
    fn etc_info_requires_strict_types_for_lane_flags_and_lists() {
        let valid = project_lane(
            r#"{"visible": true, "count": 3, "distance_m": 150, "turn_info": [1, 2, 4], "available": [1, 1, 1], "etc_info": [0, 128, 0]}"#,
        );
        assert_eq!(
            valid.get("etcInfo"),
            &Value::Array(vec![
                Value::integer(0),
                Value::integer(128),
                Value::integer(0),
            ])
        );

        // Omitted visible / distance_m default to valid bool / int, matching Python.
        let defaults = project_lane(r#"{"count": 2, "etc_info": [128, 0]}"#);
        assert_eq!(
            defaults.get("etcInfo"),
            &Value::Array(vec![Value::integer(128), Value::integer(0)])
        );

        // Items beyond MAX_LANE_VALUES (16) are ignored by the guard.
        let long_tail = project_lane(
            r#"{"count": 16, "etc_info": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,128,"bad"]}"#,
        );
        assert_eq!(
            match long_tail.get("etcInfo") {
                Value::Array(items) => items.len(),
                other => panic!("expected array, got {other:?}"),
            },
            16
        );

        // Malformed visible, count, distance_m, or list elements clear etcInfo.
        for malformed in [
            r#"{"visible": "false", "count": 2, "etc_info": [128, 0]}"#,
            r#"{"visible": 1, "count": 2, "etc_info": [128, 0]}"#,
            r#"{"visible": null, "count": 2, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": true, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": 2.0, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": "2", "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": 2, "distance_m": 100.5, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": 2, "distance_m": false, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": 2, "distance_m": null, "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": 2, "etc_info": [128.5, 0]}"#,
            r#"{"visible": true, "count": 2, "etc_info": ["128", 0]}"#,
            r#"{"visible": true, "count": 2, "etc_info": [true, 0]}"#,
            r#"{"visible": true, "count": 2, "turn_info": [1.0, 2], "etc_info": [128, 0]}"#,
            r#"{"visible": true, "count": 2, "available": ["1", 1], "etc_info": [128, 0]}"#,
        ] {
            let out = project_lane(malformed);
            assert_eq!(
                out.get("etcInfo"),
                &Value::Array(Vec::new()),
                "input={malformed}"
            );
        }
    }
}
