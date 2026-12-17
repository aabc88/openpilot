use crate::route::Diagnostic;
use openpilot_logging::{
    log_site,
    producer::Logger,
    record::{Level, Record},
    Fields, Value,
};

pub fn text(logger: &mut Logger, level: Level, message: String) {
    if let Err(error) = logger.emit(log_site!(), Record::text(level, message)) {
        eprintln!("navd logging: {error}");
    }
}

pub fn exception(logger: &mut Logger, message: &str, details: &str) {
    if let Err(error) = logger.emit(
        log_site!(),
        Record::text(Level::Error, message.to_owned()).with_exception(details.to_owned()),
    ) {
        eprintln!("navd logging: {error}");
    }
}

pub(crate) fn sanitize_access_token(text: &str) -> String {
    const NEEDLE: &str = "access_token=";
    let lower = text.to_ascii_lowercase();
    let mut sanitized = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find(NEEDLE) {
        let value_start = cursor + offset + NEEDLE.len();
        sanitized.push_str(&text[cursor..value_start]);
        sanitized.push_str("[REDACTED]");
        let value_end = text[value_start..]
            .find(|ch: char| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '&' | '#' | '\'' | '"' | ')' | ']' | '}' | ',' | ';' | '>'
                    )
            })
            .map_or(text.len(), |end| value_start + end);
        cursor = value_end;
    }
    sanitized.push_str(&text[cursor..]);
    sanitized
}

pub fn api_failure(logger: &mut Logger, status: u16, body: &str) {
    let fields: Fields = [
        ("status_code".into(), Value::Integer(i128::from(status))),
        ("text".into(), Value::Text(sanitize_access_token(body))),
        ("error".into(), Value::Bool(true)),
    ]
    .into_iter()
    .collect();
    match Record::event("API request failed", Vec::new(), fields)
        .and_then(|record| logger.emit(log_site!(), record))
    {
        Ok(_) => {}
        Err(error) => eprintln!("navd logging: {error}"),
    }
}

pub fn event(logger: &mut Logger, event: Diagnostic) {
    match event {
        Diagnostic::NewDestination {
            new,
            previous,
            place,
        } => {
            text(
                logger,
                Level::Warning,
                format!("Got new destination from NavDestination param {new}"),
            );
            let previous = previous.map_or_else(|| "None".into(), |value| value.to_string());
            let place = place.map_or_else(
                || "None".into(),
                |value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string())
                },
            );
            println!("Got new destination from NavDestination param {new} {previous} {place}");
        }
        Diagnostic::Calculating { from, to } => {
            text(
                logger,
                Level::Warning,
                format!("Calculating route {from} -> {to}"),
            );
            println!("############## Calculating route {from} -> {to}");
        }
        Diagnostic::EmptyRoute => {
            text(logger, Level::Warning, "Got empty route response".into());
            println!("Got empty route response");
        }
        Diagnostic::RequestFailed(error) => {
            exception(
                logger,
                "failed to get route",
                &sanitize_access_token(&error.to_string()),
            );
            println!("failed to get route");
        }
        Diagnostic::ComputeFailed(error) => exception(
            logger,
            "navd.failed_to_compute",
            &sanitize_access_token(&error.to_string()),
        ),
        Diagnostic::RouteLimited { original, sent } => {
            text(
                logger,
                Level::Warning,
                format!("navd route limited from {original} to {sent} points"),
            );
            println!("navd route limited: {original} -> {sent}");
        }
        Diagnostic::InvalidRoute(error) => {
            text(
                logger,
                Level::Warning,
                format!("navd: invalid Mapbox route response: {error}"),
            );
        }
        Diagnostic::DestinationReached => {
            text(logger, Level::Warning, "Destination reached".into());
            println!("Destination reached");
        }
        Diagnostic::SpeedLimit(speed) => {
            let mut value = String::new();
            match openpilot_runtime_core::python_float::write_float(speed, &mut value) {
                Ok(()) => println!("{{'maxspeed': {value}}}"),
                Err(error) => eprintln!("navd speed-limit output: {error}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_access_token;

    #[test]
    fn sanitize_access_token_redacts_query_parameters() {
        assert_eq!(
            sanitize_access_token(
                "https://api.mapbox.com/directions/v5/mapbox/driving/1,2;3,4?steps=true&access_token=pk.secret123&overview=full"
            ),
            "https://api.mapbox.com/directions/v5/mapbox/driving/1,2;3,4?steps=true&access_token=[REDACTED]&overview=full"
        );
        assert_eq!(
            sanitize_access_token("GET 'https://api.mapbox.com/v5?ACCESS_TOKEN=pk.end_of_url'"),
            "GET 'https://api.mapbox.com/v5?ACCESS_TOKEN=[REDACTED]'"
        );
        assert_eq!(
            sanitize_access_token(
                "경로 요청 실패: url=https://a?access_token=tok1&x=1 retry=https://b?access_token=tok2"
            ),
            "경로 요청 실패: url=https://a?access_token=[REDACTED]&x=1 retry=https://b?access_token=[REDACTED]"
        );
        assert_eq!(
            sanitize_access_token("connection timed out without secrets"),
            "connection timed out without secrets"
        );
    }
}
