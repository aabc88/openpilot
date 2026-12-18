use super::{Failure, Value};
use regex::Regex;
use serde_json::{Map, Value as Json};
use std::sync::OnceLock;

pub(super) const SHARE: &str = "_dashcamShare";

fn bad(message: &str) -> Failure {
    Failure::http(400, message)
}

// Match upload._reason_line, including unpaired JSON surrogates, before
// converting to Rust's scalar-only String.
fn line(points: &[u32]) -> String {
    static HIDDEN: OnceLock<Regex> = OnceLock::new();
    let hidden = HIDDEN.get_or_init(|| {
        Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").expect("literal category pattern")
    });
    let raw: String = points
        .iter()
        .take(4000)
        .map(|&point| char::from_u32(point).unwrap_or(' '))
        .collect();
    hidden
        .replace_all(&raw, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
}

fn finite(value: &Value) -> Result<f64, Failure> {
    if matches!(value, Value::Integer(_) | Value::Float(_)) {
        if let Ok(n) = value.float() {
            if n.is_finite() {
                return Ok(n);
            }
        }
    }
    Err(bad(
        "reason.at.offset and reason.at.epoch must be finite numbers",
    ))
}

fn reason_meta(reason: &Value, segments: &[String]) -> Result<Map<String, Json>, Failure> {
    let mut fields = Map::new();
    if matches!(reason, Value::Null) {
        return Ok(fields);
    }
    if !matches!(reason, Value::Object(_)) {
        return Err(bad("reason must be an object"));
    }
    if reason.has("tags") {
        let tags = match reason.get("tags") {
            Value::Array(tags)
                if tags.len() <= 20 && tags.iter().all(|tag| matches!(tag, Value::Text(_))) =>
            {
                tags
            }
            _ => return Err(bad("reason.tags must be a list of up to 20 strings")),
        };
        let mut picked = Vec::new();
        for tag in tags {
            if let Some(name) = [
                "steer",
                "brake",
                "accel",
                "disengage",
                "navdy",
                "screen",
                "other",
            ]
            .into_iter()
            .find(|name| tag.text_eq(name))
            {
                if !picked.contains(&name) {
                    picked.push(name);
                }
            }
        }
        if !picked.is_empty() {
            fields.insert("reasonTags".into(), picked.join(",").into());
        }
    }
    if reason.has("text") {
        let Value::Text(text) = reason.get("text") else {
            return Err(bad("reason.text must be a string"));
        };
        let text = line(text);
        if !text.is_empty() {
            fields.insert("reason".into(), text.into());
        }
    }
    let at = reason.get("at");
    if !matches!(at, Value::Null) {
        if !matches!(at, Value::Object(_)) {
            return Err(bad("reason.at must be an object"));
        }
        let segment = at.get("segment");
        if !matches!(segment, Value::Text(_)) {
            return Err(bad("reason.at.segment must be a string"));
        }
        let offset = finite(at.get("offset"))?;
        let epoch = match at.get("epoch") {
            Value::Null => None,
            n => Some(finite(n)?),
        };
        if let Some(name) = segments.iter().find(|name| segment.text_eq(name)) {
            if (0.0..=3600.0).contains(&offset) {
                fields.insert("reasonSegment".into(), name.clone().into());
                fields.insert("reasonOffset".into(), (offset as i64).to_string().into());
                if let Some(time) =
                    epoch.filter(|n| (1_500_000_000.0..=4_102_444_800.0).contains(n))
                {
                    fields.insert("reasonEpoch".into(), (time as i64).to_string().into());
                }
            }
        }
    }
    Ok(fields)
}

pub(super) fn parse(body: &Value, segments: &[String]) -> Result<Map<String, Json>, Failure> {
    if body.has("target") && !body.get("target").text_eq("web") {
        return Err(bad("Only the ssikssik NAS is available"));
    }
    let invalid = || bad("invalid upload note or sharing option");
    let note = match body.get("note") {
        Value::Null if !body.has("note") => String::new(),
        Value::Text(points) if points.len() <= 500 => {
            body.get("note").string().map_err(|_| invalid())?
        }
        _ => return Err(invalid()),
    };
    let share = match body.get("share") {
        Value::Null if !body.has("share") => false,
        Value::Bool(value) => *value,
        _ => return Err(invalid()),
    };
    let mut fields = reason_meta(body.get("reason"), segments)?;
    // This flag is local to one worker request, never a saved preference.
    if share {
        fields.insert(SHARE.into(), true.into());
    }
    let note = fields
        .get("reason")
        .and_then(Json::as_str)
        .unwrap_or_else(|| {
            note.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        });
    if !note.is_empty() {
        // The worker removes this local field before opening a NAS session.
        fields.insert("_dashcamNote".into(), note.into());
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn options(body: Json) -> Result<Json, Failure> {
        parse(
            &Value::parse(&body.to_string()).unwrap(),
            &["route--1".into()],
        )
        .map(Json::Object)
    }

    #[test]
    fn only_web_and_an_explicit_boolean_can_request_a_public_link() {
        for target in [
            json!("drive"),
            json!("webdav"),
            json!(" WEB "),
            json!(""),
            json!(null),
            json!(false),
            json!({}),
        ] {
            assert!(matches!(
                options(json!({"target":target})),
                Err(Failure::Http { status: 400, .. })
            ));
        }
        assert_eq!(
            options(json!({"target":"web","share":false})).unwrap(),
            json!({})
        );
        assert_eq!(options(json!({})).unwrap(), json!({}));
        assert_eq!(
            options(json!({"share":true})).unwrap(),
            json!({"_dashcamShare":true})
        );
        for value in [
            json!(null),
            json!("false"),
            json!("true"),
            json!(0),
            json!(1),
            json!([]),
            json!({}),
        ] {
            assert!(matches!(
                options(json!({"share":value})),
                Err(Failure::Http { status: 400, .. })
            ));
        }
        for note in [json!(null), json!(false), json!(1), json!("한".repeat(501))] {
            assert!(matches!(
                options(json!({"note":note})),
                Err(Failure::Http { status: 400, .. })
            ));
        }
        assert_eq!(
            options(json!({"note":"한".repeat(500)})).unwrap()["_dashcamNote"],
            "한".repeat(500)
        );
    }
    #[test]
    fn reason_checks_every_type_before_ignoring_out_of_scope_values() {
        for reason in [
            json!(false),
            json!([]),
            json!({"tags":null}),
            json!({"tags":vec!["steer";21]}),
            json!({"tags":[0]}),
            json!({"text":false}),
            json!({"at":""}),
            json!({"at":{}}),
            json!({"at":{"segment":"other--3","offset":false}}),
            json!({"at":{"segment":"other--3","offset":1,"epoch":"1"}}),
        ] {
            assert!(matches!(
                options(json!({"reason":reason})),
                Err(Failure::Http { status: 400, .. })
            ));
        }
        assert!(finite(&Value::Float(f64::INFINITY)).is_err());
        assert!(finite(&Value::Float(f64::NAN)).is_err());
        assert_eq!(options(json!({"note":"  문제  ","reason":{"tags":["bad"],"at":{"segment":"other--3","offset":1}}})).unwrap(),json!({"_dashcamNote":"문제"}));
    }
    #[test]
    fn reason_metadata_is_bounded_deduplicated_and_tied_to_the_selection() {
        let value=options(json!({"note":"unused","reason":{"tags":["brake","other","brake","unknown"],"text":"한\u{202e}글\n\t test","at":{"segment":"route--1","offset":25.9,"epoch":1750000000.9}}})).unwrap();
        assert_eq!(
            value,
            json!({"_dashcamNote":"한 글 test","reason":"한 글 test","reasonTags":"brake,other","reasonSegment":"route--1","reasonOffset":"25","reasonEpoch":"1750000000"})
        );
        assert_eq!(line(&[65, 0xd800, 66]), "A B");
        assert_eq!(line(&[65; 4010]), "A".repeat(300));
        assert_eq!(
            options(json!({"reason":{"at":{"segment":"route--1","offset":3600,"epoch":42}}}))
                .unwrap(),
            json!({"reasonSegment":"route--1","reasonOffset":"3600"})
        );
    }
}
