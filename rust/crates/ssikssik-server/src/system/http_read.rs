use super::http::{error, reply};
use crate::{
    http::{Application, Body, RequestBody},
    Error, Value,
};
use hyper::{Method, Request, Response, StatusCode};
use openpilot_params::Params;
use std::sync::Arc;

const GPS_SPEED_BIN_LO: f64 = 0.90;
const GPS_SPEED_BIN_STEP: f64 = 0.0005;
const GPS_SPEED_MIN_SAMPLES: i64 = 300;

fn empty_gps_speed() -> Value {
    Value::object([
        ("enabled", Value::Bool(false)),
        ("ratio", Value::Float(0.0)),
        ("samples", Value::integer(0)),
        ("min_samples", Value::integer(GPS_SPEED_MIN_SAMPLES)),
        ("p10", Value::Null),
        ("p90", Value::Null),
    ])
}

fn round4(value: f64) -> f64 {
    let rounded = format!("{value:.4}").parse().unwrap_or(value);
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn parse_hist_count(value: &serde_json::Value) -> Option<f64> {
    let count = match value {
        serde_json::Value::Number(number) => number.as_f64()?,
        serde_json::Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    count.is_finite().then_some(count)
}

pub(crate) fn gps_speed_status(params: Option<&Params>) -> Value {
    let Ok(Some(params)) = super::fresh::reopen(params) else {
        return empty_gps_speed();
    };
    let mut bins: Vec<(i64, f64)> = Vec::new();
    match params.get("GpsSpeedHist") {
        Ok(Some(bytes)) if !bytes.is_empty() => {
            let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(&bytes) else {
                return empty_gps_speed();
            };
            for (key, value) in map {
                let Ok(bin) = key.trim().parse::<i64>() else {
                    return empty_gps_speed();
                };
                let Some(count) = parse_hist_count(&value) else {
                    return empty_gps_speed();
                };
                if count > 0.0 {
                    bins.push((bin, count));
                }
            }
        }
        Ok(_) => {}
        Err(_) => return empty_gps_speed(),
    }
    bins.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.total_cmp(&right.1)));
    let total: f64 = bins.iter().map(|(_, count)| *count).sum();
    if !total.is_finite() || total < 0.0 || total > i64::MAX as f64 {
        return empty_gps_speed();
    }
    let quantile = |q: f64| -> Value {
        if total <= 0.0 {
            return Value::Null;
        }
        let target = q * total;
        let mut acc = 0.0;
        for &(bin, count) in &bins {
            acc += count;
            if acc >= target {
                let ratio = GPS_SPEED_BIN_LO + (bin as f64) * GPS_SPEED_BIN_STEP;
                return Value::Float(round4(ratio));
            }
        }
        Value::Null
    };
    let enabled = match params.get_bool("GpsSpeedCalib") {
        Ok(value) => value,
        Err(_) => return empty_gps_speed(),
    };
    let ratio = match params.get("GpsSpeedRatio") {
        Ok(Some(bytes)) => std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value != 0.0)
            .unwrap_or(0.0),
        Ok(None) => 0.0,
        Err(_) => return empty_gps_speed(),
    };
    let samples = total.round_ties_even() as i64;
    Value::object([
        ("enabled", Value::Bool(enabled)),
        ("ratio", Value::Float(ratio)),
        ("samples", Value::integer(samples)),
        ("min_samples", Value::integer(GPS_SPEED_MIN_SAMPLES)),
        ("p10", quantile(0.1)),
        ("p90", quantile(0.9)),
    ])
}

pub async fn handle(
    request: Request<RequestBody>,
    app: Arc<Application>,
    path: &str,
) -> Response<Body> {
    let head = request.method() == Method::HEAD;
    let force = url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
        .find(|(key, _)| key == "force")
        .is_some_and(|(_, value)| value == "1");
    if path == "/api/device_network" && !force {
        let value = (|| {
            let params = app
                .params
                .lock()
                .map_err(|_| Error::Source("Params lock poisoned".into()))?;
            app.system.network.snapshot(&params)
        })();
        return match value {
            Ok(value) => reply(
                StatusCode::OK,
                Value::object([("ok", Value::Bool(true)), ("network", value)]),
                head,
            ),
            Err(failure) => error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &failure.to_string(),
                head,
            ),
        };
    }
    let path = path.to_owned();
    let result = tokio::task::spawn_blocking(move || -> Result<Option<Value>, Error> {
        match path.as_str() {
            "/api/device_network" => {
                let probe = app.system.network.probe();
                let params = app
                    .params
                    .lock()
                    .map_err(|_| Error::Source("Params lock poisoned".into()))?;
                Ok(Some(Value::object([
                    ("ok", Value::Bool(true)),
                    ("network", app.system.network.publish(probe, &params)?),
                ])))
            }
            "/api/calibration_status" => {
                let params = app
                    .params
                    .lock()
                    .map_err(|_| Error::Source("Params lock poisoned".into()))?
                    .native_params()
                    .cloned();
                Ok(Some(Value::object([
                    ("ok", Value::Bool(true)),
                    ("calibration", super::calibration::status(params.as_ref())?),
                    ("gps_speed", gps_speed_status(params.as_ref())),
                ])))
            }
            "/api/regulatory" => {
                let path = &app.system.regulatory;
                if !path.is_file() {
                    return Ok(None);
                }
                let bytes =
                    std::fs::read(path).map_err(|error| crate::state::io_error(error, path))?;
                let html = String::from_utf8_lossy(&bytes)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");
                Ok(Some(Value::object([
                    ("ok", Value::Bool(true)),
                    ("html", Value::text(&html)),
                ])))
            }
            _ => Err(Error::Source("unregistered system read".into())),
        }
    })
    .await;
    match result {
        Ok(Ok(Some(value))) => reply(StatusCode::OK, value, head),
        Ok(Ok(None)) => error(StatusCode::NOT_FOUND, "regulatory info unavailable", head),
        Ok(Err(failure)) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &failure.to_string(),
            head,
        ),
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &failure.to_string(),
            head,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, params::Backend};
    use hyper::{server::conn::http1, service::service_fn};
    use hyper_util::rt::TokioIo;
    use serde_json::{json, Value as Json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn as_json(value: Value) -> Json {
        serde_json::from_str(&value.encode().unwrap()).unwrap()
    }

    #[test]
    fn gps_speed_status_handles_missing_and_empty_histograms() {
        assert_eq!(
            as_json(gps_speed_status(None)),
            json!({
                "enabled": false,
                "ratio": 0.0,
                "samples": 0,
                "min_samples": 300,
                "p10": null,
                "p90": null
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(&dir.path().join("params"), "d").unwrap();
        assert_eq!(
            as_json(gps_speed_status(Some(&params))),
            json!({
                "enabled": false,
                "ratio": 0.0,
                "samples": 0,
                "min_samples": 300,
                "p10": null,
                "p90": null
            })
        );

        params.put_bool("GpsSpeedCalib", true).unwrap();
        params.put("GpsSpeedRatio", b"0.9815").unwrap();
        params.put("GpsSpeedHist", b"{}").unwrap();
        assert_eq!(
            as_json(gps_speed_status(Some(&params))),
            json!({
                "enabled": true,
                "ratio": 0.9815,
                "samples": 0,
                "min_samples": 300,
                "p10": null,
                "p90": null
            })
        );

        params.put("GpsSpeedHist", br#"{"140": 0, "145": -1}"#).unwrap();
        assert_eq!(
            as_json(gps_speed_status(Some(&params))),
            json!({
                "enabled": true,
                "ratio": 0.9815,
                "samples": 0,
                "min_samples": 300,
                "p10": null,
                "p90": null
            })
        );
    }

    #[test]
    fn gps_speed_status_handles_malformed_json_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(&dir.path().join("params"), "d").unwrap();
        params.put_bool("GpsSpeedCalib", true).unwrap();
        params.put("GpsSpeedRatio", b"0.975").unwrap();
        let expected = json!({
            "enabled": false,
            "ratio": 0.0,
            "samples": 0,
            "min_samples": 300,
            "p10": null,
            "p90": null
        });
        for malformed in [
            b"{not-json".as_slice(),
            b"[1, 2, 3]".as_slice(),
            b"null".as_slice(),
            b"\"garbage\"".as_slice(),
            br#"{"not-an-int": 10}"#.as_slice(),
            br#"{"140": "not-a-float"}"#.as_slice(),
            br#"{"140": true}"#.as_slice(),
        ] {
            params.put("GpsSpeedHist", malformed).unwrap();
            assert_eq!(
                as_json(gps_speed_status(Some(&params))),
                expected,
                "payload={:?}",
                String::from_utf8_lossy(malformed)
            );
        }
    }

    #[test]
    fn gps_speed_status_computes_histogram_quantiles_and_samples() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(&dir.path().join("params"), "d").unwrap();
        params.put_bool("GpsSpeedCalib", true).unwrap();
        params.put("GpsSpeedRatio", b"0.9775").unwrap();
        // Unsorted keys, fractional counts, and non-positive entries to filter out.
        params
            .put(
                "GpsSpeedHist",
                br#"{"165": 150.2, "100": 0, "155": 150.4, "180": -5}"#,
            )
            .unwrap();
        assert_eq!(
            as_json(gps_speed_status(Some(&params))),
            json!({
                "enabled": true,
                "ratio": 0.9775,
                "samples": 301,
                "min_samples": 300,
                "p10": 0.9775,
                "p90": 0.9825
            })
        );

        // Exact boundary checks: 10% lands on bin 120 (0.96), 90% lands on bin 140 (0.97).
        params
            .put("GpsSpeedHist", br#"{"160": 10, "120": 10, "140": 80}"#)
            .unwrap();
        assert_eq!(
            as_json(gps_speed_status(Some(&params))),
            json!({
                "enabled": true,
                "ratio": 0.9775,
                "samples": 100,
                "min_samples": 300,
                "p10": 0.96,
                "p90": 0.97
            })
        );
    }

    #[tokio::test]
    async fn http_calibration_status_returns_calibration_and_gps_speed() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let mut config = Config::at(tmp.path(), &data, &tmp.path().join("settings.json"));
        config.legacy_state = data.join("legacy_state");
        config.params_backup = data.join("params_backup.json");
        let params = Params::open(&tmp.path().join("params"), "d").unwrap();
        params.put_bool("GpsSpeedCalib", true).unwrap();
        params.put("GpsSpeedRatio", b"0.9775").unwrap();
        params
            .put("GpsSpeedHist", br#"{"150": 50, "155": 200, "160": 50}"#)
            .unwrap();
        let app = Application::new(config.clone(), Backend::native(params, config.state));
        let (_sound_stop, sound_rx) =
            tokio::sync::watch::channel(crate::web_sound::Shutdown::Running);
        let (sound, _launches) = crate::web_sound_http::Sessions::channel(sound_rx);
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let app_clone = Arc::clone(&app);
        let serve = service_fn(move |req| {
            let app = Arc::clone(&app_clone);
            let sound = sound.clone();
            async move {
                crate::http_routes::dispatch(crate::http::decode_request(req), app, sound).await
            }
        });
        let connection = http1::Builder::new().serve_connection(TokioIo::new(server), serve);
        let raw_req =
            "GET /api/calibration_status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let exchange = async {
            client.write_all(raw_req.as_bytes()).await.unwrap();
            let mut raw = String::new();
            client.read_to_string(&mut raw).await.unwrap();
            raw
        };
        let (served, raw_resp) = tokio::join!(connection, exchange);
        served.unwrap();
        let (headers, resp_body) = raw_resp.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200 OK"), "{headers}");
        let payload: Json = serde_json::from_str(resp_body).unwrap();
        assert_eq!(
            payload,
            json!({
                "ok": true,
                "calibration": {
                    "calibrated": false,
                    "pitch": null,
                    "yaw": null
                },
                "gps_speed": {
                    "enabled": true,
                    "ratio": 0.9775,
                    "samples": 300,
                    "min_samples": 300,
                    "p10": 0.975,
                    "p90": 0.98
                }
            })
        );
    }
}
