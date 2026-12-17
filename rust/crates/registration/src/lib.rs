//! Project registration policy; hardware discovery and the visual spinner are external interfaces.
use jsonwebtoken::Algorithm;
use openpilot_logging::{
    log_site,
    producer::Logger,
    record::{Level, Record},
};
use openpilot_logmessaged::{JsonValue, JsonView};
use openpilot_params::Params;
use openpilot_uploader::http::SigningKey;
use std::{
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod api;
mod hardware;
mod identity;
pub use hardware::NativeHardware;
pub mod utf7;
pub use api::{api_get, comma_connect_enabled, response_text, Response};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Params(#[from] openpilot_params::Error),
    #[error(transparent)]
    TypedParams(#[from] openpilot_params_typed::Error),
    #[error(transparent)]
    Logging(#[from] openpilot_logging::Error),
    #[error(transparent)]
    Signing(#[from] openpilot_uploader::TransferError),
    #[error(transparent)]
    Version(#[from] openpilot_runtime_version::Error),
    #[error(transparent)]
    Http(#[from] ureq::Error),
    #[error(transparent)]
    Request(#[from] ureq::http::Error),
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    Json(#[from] openpilot_logmessaged::JsonError),
    #[error(transparent)]
    DetectedEncoding(#[from] charset_norm::codecs::DecodeError),
    #[error("UTC datetime or registration expiration outside Python years 1..9999")]
    ClockRange,
    #[error("{0}")]
    Contract(&'static str),
    #[error("hardware: {0}")]
    Hardware(String),
    #[error("spinner: {0}")]
    Spinner(String),
    #[error("registration text contains unencodable Unicode")]
    UnicodeText,
    #[error("DongleId requires a UTF-8 STRING value")]
    IdentityType,
}

pub struct KeyPair {
    pub algorithm: Algorithm,
    pub private: String,
    pub public: String,
}

pub fn get_key_pair(persist: &Path) -> Result<Option<KeyPair>, Error> {
    for (name, algorithm) in [("id_rsa", Algorithm::RS256), ("id_ecdsa", Algorithm::ES256)] {
        let private_path = persist.join("comma").join(name);
        let public_path = private_path.with_extension("pub");
        if private_path.is_file() && public_path.is_file() {
            let mut private = File::open(private_path)?;
            let mut public = File::open(public_path)?;
            return Ok(Some(KeyPair {
                algorithm,
                private: read_text(&mut private)?,
                public: read_text(&mut public)?,
            }));
        }
    }
    Ok(None)
}
fn read_text(file: &mut File) -> Result<String, Error> {
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

pub const UNREGISTERED_DONGLE_ID: &str = "UnregisteredDevice";

pub trait Hardware {
    fn serial(&mut self) -> Result<String, Error>;
    /// JSON null means unavailable; every other value ends IMEI polling.
    fn imei(&mut self, slot: usize) -> Result<JsonValue, Error>;
}
pub trait Spinner {
    fn start(&mut self) -> Result<(), Error>;
    fn update(&mut self, text: &str) -> Result<(), Error>;
    fn close(&mut self) -> Result<(), Error>;
}
pub trait Clock {
    fn monotonic(&mut self) -> f64;
    fn unix_seconds(&mut self) -> Result<i64, Error>;
    fn sleep(&mut self, duration: Duration) -> Result<(), Error>;
}
pub struct SystemClock(Instant);
impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}
impl Clock for SystemClock {
    fn monotonic(&mut self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
    fn unix_seconds(&mut self) -> Result<i64, Error> {
        system_time_unix_seconds(SystemTime::now())
    }
    fn sleep(&mut self, duration: Duration) -> Result<(), Error> {
        std::thread::sleep(duration);
        Ok(())
    }
}

/// Convert a real system timestamp with the same floor-to-seconds and calendar range as UTC datetime.
pub fn system_time_unix_seconds(time: SystemTime) -> Result<i64, Error> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i128::from(duration.as_secs()),
        Err(error) => {
            let duration = error.duration();
            -i128::from(duration.as_secs()) - i128::from(duration.subsec_nanos() != 0)
        }
    };
    if !(-62_135_596_800..=253_402_300_799).contains(&seconds) {
        return Err(Error::ClockRange);
    }
    i64::try_from(seconds).map_err(|_| Error::ClockRange)
}

/// A valid current date may still overflow when the source adds one hour before encoding the JWT.
pub fn registration_expiration(seconds: i64) -> Result<i64, Error> {
    if !(-62_135_596_800..=253_402_297_199).contains(&seconds) {
        return Err(Error::ClockRange);
    }
    Ok(seconds + 3600)
}

pub struct Registration<'a> {
    pub params: &'a Params,
    pub persist: &'a Path,
    pub api_host: &'a str,
    pub source_root: &'a Path,
    pub logger: &'a mut Logger,
}
impl Registration<'_> {
    pub fn is_registered_device(&mut self) -> Result<bool, Error> {
        Ok(
            openpilot_params_typed::get_string(self.params, "DongleId", self.logger)?
                .is_some_and(|id| id != UNREGISTERED_DONGLE_ID),
        )
    }
    pub fn register(
        &mut self,
        hardware: &mut dyn Hardware,
        clock: &mut dyn Clock,
        spinner: Option<&mut dyn Spinner>,
    ) -> Result<JsonValue, Error> {
        self.register_with_connect(comma_connect_enabled(), hardware, clock, spinner)
    }
    pub fn register_with_connect(
        &mut self,
        connect_enabled: bool,
        hardware: &mut dyn Hardware,
        clock: &mut dyn Clock,
        mut spinner: Option<&mut dyn Spinner>,
    ) -> Result<JsonValue, Error> {
        let mut identity =
            openpilot_params_typed::get_string(self.params, "DongleId", self.logger)?
                .map(|id| JsonValue::text(&id));
        let fallback = self.persist.join("comma/dongle_id");
        if identity.is_none() && fallback_is_file(&fallback)? {
            identity = Some(JsonValue::text(
                read_text(&mut File::open(fallback)?)?
                    .trim_matches(|c: char| c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')),
            ));
        }
        if !connect_enabled {
            // Keep the real identity for local logs; never register or replace it offline.
            if let Some(identity) = identity.filter(truthy) {
                let text = identity.to_utf8().ok_or(Error::IdentityType)?;
                match self.params.put("DongleId", text.as_bytes()) {
                    Ok(()) | Err(openpilot_params::Error::Io(_)) => {}
                    Err(error) => return Err(error.into()),
                }
                return Ok(identity);
            }
            return Ok(JsonValue::text(UNREGISTERED_DONGLE_ID));
        }
        let pair = get_key_pair(self.persist)?;
        if pair.as_ref().is_none_or(|pair| pair.public.is_empty()) {
            identity = Some(JsonValue::text(UNREGISTERED_DONGLE_ID));
            self.logger.emit(
                log_site!(),
                Record::text(Level::Warning, "missing public key".into()),
            )?;
        } else if identity.is_none() {
            if let Some(spinner) = spinner.as_deref_mut() {
                spinner.start()?;
                spinner.update("registering device")?;
            }
            let serial = hardware.serial()?;
            let started = clock.monotonic();
            let mut imei1 = JsonValue::parse("null")?;
            let mut imei2 = JsonValue::parse("null")?;
            while matches!(imei1.view(), JsonView::Null) && matches!(imei2.view(), JsonView::Null) {
                match hardware
                    .imei(0)
                    .and_then(|first| hardware.imei(1).map(|second| (first, second)))
                {
                    Ok((first, second)) => {
                        imei1 = first;
                        imei2 = second;
                    }
                    Err(error) => {
                        self.exception("Error getting imei, trying again...", &error)?;
                        clock.sleep(Duration::from_secs(1))?;
                    }
                }
                if clock.monotonic() - started > 60.0 {
                    update_spinner(&mut spinner, &serial, &imei1, &imei2)?;
                }
            }
            let mut backoff = 0;
            let started = clock.monotonic();
            let pair = pair.ok_or(Error::Contract("registration key unavailable"))?;
            let key = SigningKey::from_pem(pair.algorithm, pair.private.into_bytes());
            loop {
                let result =
                    (|| {
                        let expiration = registration_expiration(clock.unix_seconds()?)?;
                        let token = key
                            .token_claims(&serde_json::json!({"register":true,"exp":expiration}))?;
                        self.logger.emit(
                            log_site!(),
                            Record::text(Level::Info, "getting pilotauth".into()),
                        )?;
                        let first = identity::query_values(&imei1)?;
                        let second = identity::query_values(&imei2)?;
                        let mut query: Vec<(&str, Option<&str>)> = first
                            .iter()
                            .map(|value| ("imei", Some(value.as_str())))
                            .chain(second.iter().map(|value| ("imei2", Some(value.as_str()))))
                            .collect();
                        query.extend([
                            ("serial", Some(serial.as_str())),
                            ("public_key", Some(pair.public.as_str())),
                            ("register_token", Some(token.as_str())),
                        ]);
                        let response = api::api_get_with_connect(
                            connect_enabled,
                            self.api_host,
                            self.source_root,
                            "v2/pilotauth/",
                            &query,
                        )?;
                        if matches!(response.status, 402 | 403) {
                            self.logger.emit(
                                log_site!(),
                                Record::text(
                                    Level::Info,
                                    format!("Unable to register device, got {}", response.status),
                                ),
                            )?;
                            Ok(JsonValue::text(UNREGISTERED_DONGLE_ID))
                        } else {
                            JsonValue::parse(&response.text)?.get("dongle_id").ok_or(
                                Error::Contract("registration response has no dongle_id key"),
                            )
                        }
                    })();
                match result {
                    Ok(id) => {
                        identity = Some(id);
                        break;
                    }
                    Err(error) => {
                        self.exception("failed to authenticate", &error)?;
                        backoff = (backoff + 1).min(15);
                        clock.sleep(Duration::from_secs(backoff))?;
                    }
                }
                if clock.monotonic() - started > 60.0 {
                    update_spinner(&mut spinner, &serial, &imei1, &imei2)?;
                }
            }
            if let Some(spinner) = spinner {
                spinner.close()?;
            }
        }
        let identity = identity.ok_or(Error::Contract("registration identity unavailable"))?;
        if truthy(&identity) {
            let text = identity.to_utf8().ok_or(Error::IdentityType)?;
            // The Cython STRING conversion can raise, but it ignores Params::put's I/O status.
            match self.params.put("DongleId", text.as_bytes()) {
                Ok(()) | Err(openpilot_params::Error::Io(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(identity)
    }
    fn exception(&mut self, text: &str, error: &Error) -> Result<(), Error> {
        self.logger.emit(
            log_site!(),
            Record::text(Level::Error, text.into()).with_exception(format!("{error}\n")),
        )?;
        Ok(())
    }
}
fn update_spinner(
    spinner: &mut Option<&mut dyn Spinner>,
    serial: &str,
    first: &JsonValue,
    second: &JsonValue,
) -> Result<(), Error> {
    if let Some(spinner) = spinner.as_deref_mut() {
        spinner.update(&format!(
            "registering device - serial: {serial}, IMEI: ({}, {})",
            identity::text(first)?,
            identity::text(second)?
        ))?;
    }
    Ok(())
}
fn truthy(value: &JsonValue) -> bool {
    match value.view() {
        JsonView::Null => false,
        JsonView::Bool(value) => value,
        JsonView::Integer(value) => value != "0",
        JsonView::Float(value) => value != 0.0,
        JsonView::Text(value) => !value.is_empty(),
        JsonView::Array(value) => !value.is_empty(),
        JsonView::Object(value) => !value.is_empty(),
    }
}

fn fallback_is_file(path: &Path) -> Result<bool, Error> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if matches!(error.raw_os_error(), Some(2 | 20 | 9 | 40)) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_logging::producer::Factory;
    use std::{
        ffi::OsString,
        fs,
        io::{Read, Write},
        net::TcpListener,
        sync::Mutex,
        thread,
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvGuard {
        fn new(key: &'static str) -> Self {
            Self {
                key,
                previous: std::env::var_os(key),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    struct ForbidHardware;
    impl Hardware for ForbidHardware {
        fn serial(&mut self) -> Result<String, Error> {
            panic!("offline registration must not query hardware serial")
        }
        fn imei(&mut self, _slot: usize) -> Result<JsonValue, Error> {
            panic!("offline registration must not poll modem IMEI")
        }
    }

    struct ForbidSpinner;
    impl Spinner for ForbidSpinner {
        fn start(&mut self) -> Result<(), Error> {
            panic!("offline registration must not start spinner")
        }
        fn update(&mut self, _text: &str) -> Result<(), Error> {
            panic!("offline registration must not update spinner")
        }
        fn close(&mut self) -> Result<(), Error> {
            panic!("offline registration must not close spinner")
        }
    }

    struct ForbidClock;
    impl Clock for ForbidClock {
        fn monotonic(&mut self) -> f64 {
            panic!("offline registration must not poll clock")
        }
        fn unix_seconds(&mut self) -> Result<i64, Error> {
            panic!("offline registration must not sign tokens")
        }
        fn sleep(&mut self, _duration: Duration) -> Result<(), Error> {
            panic!("offline registration must not sleep or retry")
        }
    }

    fn test_logger(root: &Path) -> Logger {
        Factory::new(format!("ipc://{}/log.sock", root.display()))
            .unwrap()
            .logger()
    }

    #[test]
    fn offline_registration_preserves_identity_and_falls_back_without_cloud_or_hardware() {
        for (cached, persisted, expected_return, expected_param) in [
            (
                Some("cached-id"),
                Some("persisted-id"),
                "cached-id",
                Some("cached-id"),
            ),
            (
                None,
                Some("  persisted-id\n"),
                "persisted-id",
                Some("persisted-id"),
            ),
            (None, None, UNREGISTERED_DONGLE_ID, None),
            (None, Some("   \n"), UNREGISTERED_DONGLE_ID, None),
            (
                Some(UNREGISTERED_DONGLE_ID),
                Some("persisted-id"),
                UNREGISTERED_DONGLE_ID,
                Some(UNREGISTERED_DONGLE_ID),
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let params = Params::open(&temp.path().join("params"), "d").unwrap();
            let persist = temp.path().join("persist");
            fs::create_dir_all(&persist).unwrap();
            if let Some(cached) = cached {
                params.put("DongleId", cached.as_bytes()).unwrap();
            }
            if let Some(persisted) = persisted {
                fs::create_dir_all(persist.join("comma")).unwrap();
                fs::write(persist.join("comma/dongle_id"), persisted).unwrap();
            }
            let mut logger = test_logger(temp.path());
            let mut registration = Registration {
                params: &params,
                persist: &persist,
                api_host: "http://127.0.0.1:1",
                source_root: temp.path(),
                logger: &mut logger,
            };
            let mut hardware = ForbidHardware;
            let mut clock = ForbidClock;
            let mut spinner = ForbidSpinner;
            let result = registration
                .register_with_connect(false, &mut hardware, &mut clock, Some(&mut spinner))
                .unwrap();
            assert_eq!(
                result.to_utf8().as_deref(),
                Some(expected_return),
                "cached={cached:?}, persisted={persisted:?}"
            );
            let stored = params
                .get("DongleId")
                .unwrap()
                .map(|bytes| String::from_utf8(bytes).unwrap());
            assert_eq!(
                stored.as_deref(),
                expected_param,
                "cached={cached:?}, persisted={persisted:?}"
            );
        }
    }

    #[test]
    fn enabled_registration_without_key_sets_unregistered_and_api_guard_enforces_opt_in() {
        let temp = tempfile::tempdir().unwrap();
        let params = Params::open(&temp.path().join("params"), "d").unwrap();
        params.put("DongleId", b"existing-id").unwrap();
        let persist = temp.path().join("persist");
        fs::create_dir_all(&persist).unwrap();
        let mut logger = test_logger(temp.path());

        // When enabled without a key pair, registration.py marks UnregisteredDevice.
        let mut registration = Registration {
            params: &params,
            persist: &persist,
            api_host: "http://127.0.0.1:1",
            source_root: temp.path(),
            logger: &mut logger,
        };
        let mut hardware = ForbidHardware;
        let mut clock = ForbidClock;
        let result = registration
            .register_with_connect(true, &mut hardware, &mut clock, None)
            .unwrap();
        assert_eq!(result.to_utf8().as_deref(), Some(UNREGISTERED_DONGLE_ID));
        assert_eq!(
            params.get("DongleId").unwrap().as_deref(),
            Some(UNREGISTERED_DONGLE_ID.as_bytes())
        );

        // api_get_with_connect(false, ...) rejects before touching version files or network.
        let error = api::api_get_with_connect(
            false,
            "http://127.0.0.1:1",
            temp.path(),
            "v2/pilotauth/",
            &[("serial", Some("test-serial"))],
        )
        .unwrap_err();
        assert!(matches!(error, Error::Contract("comma Connect is disabled")));

        // api_get_with_connect(true, ...) performs the HTTP request when explicitly opted in.
        let version_dir = temp.path().join("openpilot/common");
        fs::create_dir_all(&version_dir).unwrap();
        fs::write(
            version_dir.join("version.h"),
            "#define COMMA_VERSION \"0.9.9-test\"\n",
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            let body = r#"{"dongle_id":"reg1234"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            stream.flush().unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        let response = api::api_get_with_connect(
            true,
            &format!("http://{addr}"),
            temp.path(),
            "v2/pilotauth/",
            &[("serial", Some("abc123"))],
        )
        .unwrap();
        let raw_request = server.join().unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.text, r#"{"dongle_id":"reg1234"}"#);
        assert!(raw_request.starts_with("POST /v2/pilotauth/?serial=abc123 HTTP/1.1"));
    }

    #[test]
    fn comma_connect_enabled_env_gate_requires_exact_one() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::new("COMMA_CONNECT_ENABLED");

        std::env::remove_var("COMMA_CONNECT_ENABLED");
        assert!(!comma_connect_enabled());

        for disabled in ["", "0", "false", "true", "yes", "1 ", " 1"] {
            std::env::set_var("COMMA_CONNECT_ENABLED", disabled);
            assert!(
                !comma_connect_enabled(),
                "expected disabled for {disabled:?}"
            );
        }

        let temp = tempfile::tempdir().unwrap();
        std::env::remove_var("COMMA_CONNECT_ENABLED");
        let error = api_get("http://127.0.0.1:1", temp.path(), "v2/pilotauth/", &[]).unwrap_err();
        assert!(matches!(error, Error::Contract("comma Connect is disabled")));

        let params = Params::open(&temp.path().join("params"), "d").unwrap();
        params.put("DongleId", b"keep-me").unwrap();
        let mut logger = test_logger(temp.path());
        let mut registration = Registration {
            params: &params,
            persist: temp.path(),
            api_host: "http://127.0.0.1:1",
            source_root: temp.path(),
            logger: &mut logger,
        };
        let mut hardware = ForbidHardware;
        let mut clock = ForbidClock;
        let identity = registration
            .register(&mut hardware, &mut clock, None)
            .unwrap();
        assert_eq!(identity.to_utf8().as_deref(), Some("keep-me"));

        std::env::set_var("COMMA_CONNECT_ENABLED", "1");
        assert!(comma_connect_enabled());
    }
}
