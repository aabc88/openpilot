use crate::{Error, Value};

pub(super) const FILE_LIMIT: usize = 8 * 1024 * 1024;

pub(super) fn pretty(value: &Value, depth: usize) -> Result<String, Error> {
    let padding = "  ".repeat(depth + 1);
    let rows = match value {
        Value::Text(points) => {
            return crate::state_json::utf8_text(
                &points
                    .iter()
                    .map(|point| {
                        if char::from_u32(*point).is_some() {
                            *point
                        } else {
                            u32::from('?')
                        }
                    })
                    .collect::<Vec<_>>(),
                "",
            );
        }
        Value::Array(items) if !items.is_empty() => {
            let rows = items
                .iter()
                .map(|item| Ok(format!("{padding}{}", pretty(item, depth + 1)?)))
                .collect::<Result<Vec<_>, Error>>()?;
            return Ok(format!("[\n{}\n{}]", rows.join(",\n"), "  ".repeat(depth)));
        }
        Value::Object(fields) if !fields.is_empty() => fields
            .iter()
            .map(|(key, value)| {
                Ok(format!(
                    "{padding}{}: {}",
                    pretty(&Value::Text(key.clone()), depth + 1)?,
                    pretty(value, depth + 1)?
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?,
        Value::Null
        | Value::Bool(_)
        | Value::Integer(_)
        | Value::Float(_)
        | Value::Array(_)
        | Value::Object(_) => return value.encode().map_err(Error::from),
    };
    Ok(format!(
        "{{\n{}\n{}}}",
        rows.join(",\n"),
        "  ".repeat(depth)
    ))
}
pub(super) fn limit(text: String) -> String {
    if text.len() <= FILE_LIMIT {
        return text;
    }
    let each = (FILE_LIMIT / 2 - 128_000).max(256_000);
    format!(
        "{}\n\n# ===== NAS UPLOAD TRUNCATED original_bytes={} limit={FILE_LIMIT} =====\n\n{}",
        String::from_utf8_lossy(&text.as_bytes()[..each]),
        text.len(),
        String::from_utf8_lossy(&text.as_bytes()[text.len() - each..])
    )
}
fn clean(name: &str) -> String {
    name.trim_matches(crate::tools::text::whitespace)
        .replace(['\\', '/'], "_")
}
pub(super) fn filename(name: &str) -> String {
    let name = clean(name);
    if !name.is_empty() && name.ends_with(".txt") {
        return name.chars().take(180).collect();
    }
    format!(
        "ssikssik_vision_diag_{}.txt",
        chrono::Utc::now().format("%Y-%m-%dT%H-%M-%SZ")
    )
}
