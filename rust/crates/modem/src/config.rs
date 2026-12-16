use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

/// Filesystem and executable locations are injectable for owned, offline fixtures.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub at_port: PathBuf,
    pub ppp_port: PathBuf,
    pub lock: PathBuf,
    pub state: PathBuf,
    pub params: PathBuf,
    pub statistics: PathBuf,
    pub modem_manager: PathBuf,
    pub sudo: PathBuf,
    pub ip: PathBuf,
    pub launcher: PathBuf,
    pub serial_timeout_ms: u64,
    pub state_wait_ms: u64,
    pub iccid_interval: f64,
    pub device_model: PathBuf,
    pub device_type: Option<String>,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            at_port: "/dev/modem_at0".into(),
            ppp_port: "/dev/modem_at1".into(),
            lock: "/dev/shm/modem.lock".into(),
            state: "/dev/shm/modem".into(),
            params: "/data/params/d".into(),
            statistics: "/sys/class/net/ppp0/statistics".into(),
            modem_manager: "/lib/systemd/system/ModemManager.service".into(),
            sudo: "sudo".into(),
            ip: "ip".into(),
            launcher: "openpilot-process-child".into(),
            serial_timeout_ms: 5000,
            state_wait_ms: 1000,
            iccid_interval: 60.0,
            device_model: "/sys/firmware/devicetree/base/model".into(),
            device_type: None,
        }
    }
}
pub fn parse_device_model(raw: &str) -> String {
    raw.trim_matches('\0')
        .trim()
        .rsplit("comma ")
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
}
impl Config {
    pub fn serial_timeout(&self) -> Duration {
        Duration::from_millis(self.serial_timeout_ms)
    }
    pub fn resolve_device_type(&self) -> Result<String, std::io::Error> {
        if let Some(device_type) = &self.device_type {
            return Ok(device_type.trim().to_owned());
        }
        let raw = std::fs::read_to_string(&self.device_model)?;
        Ok(parse_device_model(&raw))
    }
    pub fn param(&self, key: &str) -> Result<String, std::io::Error> {
        match std::fs::read_to_string(self.params.join(key)) {
            Ok(value) => Ok(value.trim().to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_device_model, Config};
    use std::{fs, io::ErrorKind, path::PathBuf};

    #[test]
    fn parse_device_model_and_config_resolution() {
        assert_eq!(parse_device_model("comma tici\0"), "tici");
        assert_eq!(parse_device_model("comma tizi\0\0"), "tizi");
        assert_eq!(parse_device_model("comma mici\n\0"), "mici");
        assert_eq!(parse_device_model("  comma tizi \0"), "tizi");
        assert_eq!(parse_device_model("comma comma tizi\0"), "tizi");
        assert_eq!(parse_device_model("custom-board\0"), "custom-board");
        assert_eq!(parse_device_model(""), "");

        let legacy: Config = serde_json::from_str(
            r#"{"at_port":"/tmp/at0","ppp_port":"/tmp/at1","serial_timeout_ms":1234}"#,
        )
        .unwrap();
        assert_eq!(
            legacy.device_model,
            PathBuf::from("/sys/firmware/devicetree/base/model")
        );
        assert_eq!(legacy.device_type, None);
        assert!(serde_json::from_str::<Config>(r#"{"unknown_field":true}"#).is_err());

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-model");

        let explicit = Config {
            device_model: missing.clone(),
            device_type: Some("tizi".into()),
            ..Config::default()
        };
        assert_eq!(explicit.resolve_device_type().unwrap(), "tizi");

        let model_path = dir.path().join("model");
        fs::write(&model_path, "comma tici\0").unwrap();
        let from_file = Config {
            device_model: model_path,
            device_type: None,
            ..Config::default()
        };
        assert_eq!(from_file.resolve_device_type().unwrap(), "tici");

        let fail_closed = Config {
            device_model: missing,
            device_type: None,
            ..Config::default()
        };
        assert_eq!(
            fail_closed.resolve_device_type().unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }
}
