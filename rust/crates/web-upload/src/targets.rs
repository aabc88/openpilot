use crate::{
    compatibility::{or_empty, strip, truncate},
    Error, Fields, Value,
};
use std::collections::BTreeMap;

/// ssikssik-pilot's receiver (tools/ssikssik_upload_server). Logs from devices
/// running this port must not land on legacy or original-project servers.
pub const DEFAULT_WEB_UPLOAD_URL: &str = "https://logs.ssikssik.synology.me";
/// Carrot Logs is the original project's forum; it is only used when
/// CARROT_TMUX_WEB_UPLOAD_URL names a destination.
pub const DEFAULT_TMUX_WEB_UPLOAD_URL: &str = "";
/// Saved settings holding one of these are moved to the current default.
pub const LEGACY_WEB_UPLOAD_URLS: [&str; 4] = [
    "https://op.wjcloud.kr",
    "https://shind0.synology.me",
    "https://upload.shind0.synology.me",
    "https://lunabox.myqnapcloud.com:18443",
];

#[derive(Debug, Default, serde::Deserialize)]
pub struct Environment {
    #[serde(default)]
    pub upload_url: String,
    #[serde(default)]
    pub upload_token: String,
    #[serde(default)]
    pub tmux_url: String,
}
impl Environment {
    pub fn for_runtime() -> Result<Self, std::env::VarError> {
        fn optional(name: &str) -> Result<String, std::env::VarError> {
            match std::env::var(name) {
                Ok(value) => Ok(value),
                Err(std::env::VarError::NotPresent) => Ok(String::new()),
                Err(error) => Err(error),
            }
        }
        Ok(Self {
            upload_url: optional("CARROT_WEB_UPLOAD_URL")?,
            upload_token: optional("CARROT_WEB_UPLOAD_TOKEN")?,
            tmux_url: optional("CARROT_TMUX_WEB_UPLOAD_URL")?,
        })
    }
}
#[derive(Debug, serde::Serialize)]
pub struct Target {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

pub fn normalize_base_url(value: &str, default: &str) -> Result<String, Error> {
    let mut value = strip(value).trim_end_matches('/');
    if value.is_empty() {
        value = strip(default).trim_end_matches('/');
    }
    if !value.is_empty() && !value.starts_with("http://") && !value.starts_with("https://") {
        return Err(Error::InvalidBaseUrl);
    }
    Ok(value.into())
}
pub fn web_settings(
    settings: &Fields,
    environment: &Environment,
) -> Result<(String, String), Error> {
    let current = or_empty(settings.get("web_upload_url"))?;
    let legacy = or_empty(settings.get("toss_upload_url"))?;
    let base = [
        strip(&environment.upload_url),
        strip(&current),
        strip(&legacy),
        DEFAULT_WEB_UPLOAD_URL,
    ]
    .into_iter()
    .find(|value| !value.is_empty())
    .unwrap_or(DEFAULT_WEB_UPLOAD_URL);
    let base = normalize_base_url(base, "")?;
    let base = if LEGACY_WEB_UPLOAD_URLS.contains(&base.to_lowercase().as_str()) {
        DEFAULT_WEB_UPLOAD_URL.into()
    } else {
        base
    };
    Ok((base, strip(&environment.upload_token).into()))
}
pub fn api_url(base: &str, parts: &[&str]) -> Result<String, Error> {
    let base = normalize_base_url(base, "")?;
    if base.is_empty() {
        return Err(Error::MissingBaseUrl);
    }
    let mut quoted = Vec::with_capacity(parts.len());
    for part in parts {
        let mut output = String::new();
        for byte in part.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                output.push(char::from(byte));
            } else {
                use std::fmt::Write;
                write!(output, "%{byte:02X}")?;
            }
        }
        quoted.push(output);
    }
    Ok(format!("{base}/api/v1/{}", quoted.join("/")))
}
pub fn tmux_target(
    settings: &Fields,
    environment: &Environment,
    session_token: &str,
) -> Result<Target, Error> {
    let (base, token) = web_settings(settings, environment)?;
    let token = if session_token.is_empty() {
        &token
    } else {
        session_token
    };
    let token = strip(token);
    if token.is_empty() {
        carrot_logs_target(environment)
    } else {
        Ok(Target {
            url: api_url(&base, &["tmux", "upload"])?,
            headers: BTreeMap::from([("Authorization".into(), format!("Bearer {token}"))]),
        })
    }
}
pub fn carrot_logs_configured(environment: &Environment) -> bool {
    !strip(&environment.tmux_url).is_empty() || !DEFAULT_TMUX_WEB_UPLOAD_URL.is_empty()
}
pub fn carrot_logs_target(environment: &Environment) -> Result<Target, Error> {
    let url = normalize_base_url(&environment.tmux_url, DEFAULT_TMUX_WEB_UPLOAD_URL)?;
    if url.is_empty() {
        return Err(Error::MissingBaseUrl);
    }
    Ok(Target {
        url,
        headers: BTreeMap::new(),
    })
}
pub fn device_id(metadata: &Fields) -> Result<String, Error> {
    for key in [
        "dongleId",
        "dongle_id",
        "deviceId",
        "device_id",
        "serial",
        "device_serial",
    ] {
        let value = or_empty(metadata.get(key))?;
        let value = strip(&value);
        if !value.is_empty() && !["unknown", "none"].contains(&value.to_lowercase().as_str()) {
            return Ok(value.into());
        }
    }
    Ok("unknown".into())
}
pub fn session_payload(metadata: &Fields, purpose: &str) -> Result<Fields, Error> {
    let mut output = metadata
        .iter()
        .filter(|(key, _)| key.as_str() != "archiveTag")
        .map(|(key, value)| {
            Ok((
                key.clone(),
                Value::Text(truncate(&or_empty(Some(value))?, 160)),
            ))
        })
        .collect::<Result<Fields, Error>>()?;
    output.insert("deviceId".into(), Value::Text(device_id(metadata)?));
    output.insert("purpose".into(), Value::Text(purpose.into()));
    Ok(output)
}

pub(crate) fn session_payload_with_tag(
    metadata: &Fields,
    purpose: &str,
    base_url: &str,
    tag_for: impl FnOnce(&str) -> Option<String>,
) -> Result<Fields, Error> {
    let mut output = session_payload(metadata, purpose)?;
    if base_url == DEFAULT_WEB_UPLOAD_URL {
        if let Some(tag) = tag_for(base_url).filter(|tag| !tag.is_empty()) {
            output.insert("archiveTag".into(), Value::Text(tag));
        }
    }
    Ok(output)
}

pub fn session_payload_for(
    metadata: &Fields,
    purpose: &str,
    base_url: &str,
) -> Result<Fields, Error> {
    session_payload_with_tag(metadata, purpose, base_url, crate::archive::tag_for)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::Text((*v).to_owned())))
            .collect()
    }

    #[test]
    fn default_and_legacy_urls_align_with_ssikssik_nas() {
        assert_eq!(DEFAULT_WEB_UPLOAD_URL, "https://logs.ssikssik.synology.me");
        assert!(LEGACY_WEB_UPLOAD_URLS.contains(&"https://op.wjcloud.kr"));
        assert!(LEGACY_WEB_UPLOAD_URLS.contains(&"https://shind0.synology.me"));
        assert!(LEGACY_WEB_UPLOAD_URLS.contains(&"https://upload.shind0.synology.me"));
        assert!(LEGACY_WEB_UPLOAD_URLS.contains(&"https://lunabox.myqnapcloud.com:18443"));
        assert!(!LEGACY_WEB_UPLOAD_URLS.contains(&DEFAULT_WEB_UPLOAD_URL));
    }

    #[test]
    fn normalize_base_url_trims_slashes_applies_default_and_validates_scheme() {
        assert_eq!(
            normalize_base_url("  https://upload.example///  ", "").unwrap(),
            "https://upload.example"
        );
        assert_eq!(
            normalize_base_url("   ", "https://logs.ssikssik.synology.me/").unwrap(),
            DEFAULT_WEB_UPLOAD_URL
        );
        assert_eq!(normalize_base_url("", "").unwrap(), "");
        assert!(matches!(
            normalize_base_url("ftp://upload.example", ""),
            Err(Error::InvalidBaseUrl)
        ));
        assert!(matches!(
            normalize_base_url("upload.example", ""),
            Err(Error::InvalidBaseUrl)
        ));
    }

    #[test]
    fn web_settings_migrates_legacy_urls_and_preserves_custom_urls() {
        let empty = Fields::new();
        let env = Environment::default();
        assert_eq!(
            web_settings(&empty, &env).unwrap(),
            (DEFAULT_WEB_UPLOAD_URL.to_owned(), String::new())
        );

        for legacy in [
            "https://op.wjcloud.kr",
            "https://shind0.synology.me",
            "https://SHIND0.synology.me/",
            "https://upload.shind0.synology.me///",
            "https://lunabox.myqnapcloud.com:18443",
            "https://LUNABOX.myqnapcloud.com:18443/",
        ] {
            for key in ["web_upload_url", "toss_upload_url"] {
                let settings = fields(&[(key, legacy)]);
                let (base, token) = web_settings(&settings, &env).unwrap();
                assert_eq!(base, DEFAULT_WEB_UPLOAD_URL, "key={key} legacy={legacy}");
                assert!(token.is_empty());
            }
            let legacy_env = Environment {
                upload_url: legacy.to_owned(),
                upload_token: " tok ".to_owned(),
                tmux_url: String::new(),
            };
            let (base, token) = web_settings(&empty, &legacy_env).unwrap();
            assert_eq!(base, DEFAULT_WEB_UPLOAD_URL, "env legacy={legacy}");
            assert_eq!(token, "tok");
        }

        let custom_settings = fields(&[("web_upload_url", "https://custom.example/")]);
        assert_eq!(
            web_settings(&custom_settings, &env).unwrap(),
            ("https://custom.example".to_owned(), String::new())
        );
        let custom_env = Environment {
            upload_url: "http://127.0.0.1:8080/".to_owned(),
            upload_token: "env-token".to_owned(),
            tmux_url: String::new(),
        };
        assert_eq!(
            web_settings(&custom_settings, &custom_env).unwrap(),
            ("http://127.0.0.1:8080".to_owned(), "env-token".to_owned())
        );

        let target = tmux_target(&empty, &env, "session-token").unwrap();
        assert_eq!(
            target.url,
            "https://logs.ssikssik.synology.me/api/v1/tmux/upload"
        );
        assert_eq!(
            target.headers.get("Authorization").map(String::as_str),
            Some("Bearer session-token")
        );
    }

    #[test]
    fn api_url_quotes_every_path_component_and_rejects_empty_base() {
        assert_eq!(
            api_url(
                "https://upload.example/",
                &["upload", "car name/id", "route|0", "qlog.zst"],
            )
            .unwrap(),
            "https://upload.example/api/v1/upload/car%20name%2Fid/route%7C0/qlog.zst"
        );
        assert!(matches!(
            api_url("", &["session"]),
            Err(Error::MissingBaseUrl)
        ));
    }

    #[test]
    fn archive_tag_is_local_and_only_for_default_nas() {
        let long_note = "a".repeat(200);
        let metadata = fields(&[
            ("archiveTag", "supplied-by-caller"),
            ("dongleId", "fixture-test"),
            ("note", &long_note),
        ]);

        let base_payload = session_payload(&metadata, "dashcam").unwrap();
        assert!(!base_payload.contains_key("archiveTag"));
        assert_eq!(
            base_payload.get("deviceId"),
            Some(&Value::Text("fixture-test".to_owned()))
        );
        assert_eq!(
            base_payload.get("purpose"),
            Some(&Value::Text("dashcam".to_owned()))
        );
        assert_eq!(
            base_payload.get("note"),
            Some(&Value::Text("a".repeat(160)))
        );

        let for_custom =
            session_payload_for(&metadata, "dashcam", "https://other.invalid").unwrap();
        assert!(!for_custom.contains_key("archiveTag"));
        let for_default =
            session_payload_for(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL).unwrap();
        assert_ne!(
            for_default.get("archiveTag"),
            Some(&Value::Text("supplied-by-caller".to_owned()))
        );

        let untagged =
            session_payload_with_tag(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL, |_| None)
                .unwrap();
        assert!(!untagged.contains_key("archiveTag"));

        let empty_tag =
            session_payload_with_tag(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL, |_| {
                Some(String::new())
            })
            .unwrap();
        assert!(!empty_tag.contains_key("archiveTag"));

        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path();
        let boot = config.join("cmdline");
        let marker = config.join("owner.sha256");
        fs::write(&boot, "test androidboot.serialno=test-only debug").unwrap();
        fs::write(&marker, format!("{:x}\n", Sha256::digest(b"test-only"))).unwrap();

        for purpose in ["tmux", "dashcam", "test"] {
            let nas_payload =
                session_payload_with_tag(&metadata, purpose, DEFAULT_WEB_UPLOAD_URL, |base| {
                    crate::archive::session_tag(base, config, &boot)
                })
                .unwrap();
            assert_eq!(
                nas_payload.get("archiveTag"),
                Some(&Value::Text("private-79ea8a91af2613d20cf393dd".to_owned()))
            );
            assert_eq!(
                nas_payload.get("purpose"),
                Some(&Value::Text(purpose.to_owned()))
            );

            for custom_url in [
                "https://other.invalid",
                "https://lunabox.myqnapcloud.com:18443",
                "https://logs.ssikssik.synology.me/",
                "http://127.0.0.1:8080",
            ] {
                let custom_payload =
                    session_payload_with_tag(&metadata, purpose, custom_url, |base| {
                        crate::archive::session_tag(base, config, &boot)
                    })
                    .unwrap();
                assert!(
                    !custom_payload.contains_key("archiveTag"),
                    "custom_url={custom_url} purpose={purpose}"
                );
            }
        }

        fs::write(&boot, "androidboot.serialno=other").unwrap();
        let mismatched =
            session_payload_with_tag(&metadata, "dashcam", DEFAULT_WEB_UPLOAD_URL, |base| {
                crate::archive::session_tag(base, config, &boot)
            })
            .unwrap();
        assert!(!mismatched.contains_key("archiveTag"));

        // Caller metadata is never mutated.
        assert_eq!(
            metadata.get("archiveTag"),
            Some(&Value::Text("supplied-by-caller".to_owned()))
        );
    }
}
