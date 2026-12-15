//! Original web_settings.py and web_capabilities.py policies and persistence.
mod capabilities;
mod catalog;
mod catalog_cache;
mod coercion;
mod layout;
mod schema;
#[cfg(test)]
mod tests;

use crate::{json_fields::set, Error, Value};
pub use capabilities::{capability_client_spec, is_known_capability, resolve_capabilities};
pub use catalog::Catalog;
pub use catalog_cache::{clear_catalog_cache, load_catalog};
pub use schema::{client_spec, defaults, defaults_for_capability};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct WebSettings {
    settings_path: PathBuf,
    catalog_path: PathBuf,
}

pub fn sanitize(raw: &Value, catalog: &Catalog) -> Result<Value, Error> {
    let mut settings = defaults();
    for field in schema::FIELDS {
        let value = if raw.has(field.key) {
            raw.get(field.key).clone()
        } else {
            field.default()
        };
        set(&mut settings, field.key, field.coerce(&value)?)?;
    }
    for orientation in ["horizontal", "vertical"] {
        let keys = [
            format!("carrot_navi_{orientation}_area_1"),
            format!("carrot_navi_{orientation}_area_2"),
        ];
        let areas =
            catalog.normalize_layout([settings.get(&keys[0]), settings.get(&keys[1])], "live")?;
        for (key, area) in keys.iter().zip(areas) {
            set(&mut settings, key, Value::text(&area))?;
        }
    }
    Ok(settings)
}

/// Drops this port's upload default from a file an earlier build wrote it to,
/// leaving every other key as it is, so carrot-wip uses its own default again.
pub fn forget_stored_upload_default(path: &Path) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(mut value @ Value::Object(_)) = Value::parse(&text) else {
        return;
    };
    let Value::Object(fields) = &mut value else {
        return;
    };
    let before = fields.len();
    fields.retain(|(name, value)| {
        !(name
            .iter()
            .copied()
            .eq("web_upload_url".chars().map(u32::from))
            && value.text_eq(openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL))
    });
    if fields.len() == before {
        return;
    }
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    if crate::state_json::write_json(&temporary, &value).is_ok() {
        let _ = fs::rename(&temporary, path);
    }
}

impl WebSettings {
    pub fn new(settings_path: &Path, catalog_path: &Path) -> Self {
        Self {
            settings_path: settings_path.into(),
            catalog_path: catalog_path.into(),
        }
    }
    pub fn catalog(&self) -> Catalog {
        load_catalog(&self.catalog_path)
    }
    pub fn client_spec(&self) -> Value {
        client_spec(&self.catalog())
    }

    pub fn read(&self) -> Result<Value, Error> {
        let mut raw = match fs::read_to_string(&self.settings_path) {
            Ok(text) => match Value::parse(&text) {
                Ok(value @ Value::Object(_)) => value,
                Ok(
                    Value::Null
                    | Value::Bool(_)
                    | Value::Integer(_)
                    | Value::Float(_)
                    | Value::Text(_)
                    | Value::Array(_),
                )
                | Err(_) => return Ok(defaults()),
            },
            Err(_) => return Ok(defaults()),
        };
        for orientation in ["horizontal", "vertical"] {
            for (suffix, value) in [
                ("mode", "split"),
                ("area_1", "vision"),
                ("area_2", "navigation"),
            ] {
                let key = format!("carrot_navi_{orientation}_{suffix}");
                if !raw.has(&key) {
                    set(&mut raw, &key, Value::text(value))?;
                }
            }
        }
        sanitize(&raw, &self.catalog())
    }

    pub fn write(&self, settings: &Value) -> Result<Value, Error> {
        let clean = sanitize(settings, &self.catalog())?;
        let parent = self.settings_path.parent().unwrap_or_else(|| Path::new(""));
        fs::create_dir_all(parent)?;
        let mut temporary = self.settings_path.as_os_str().to_os_string();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        // This file is shared with branches that accept configurable endpoints.
        // Expose the fixed NAS in the API only, so each branch uses its own default.
        let mut stored = clean.clone();
        if let Value::Object(fields) = &mut stored {
            fields.retain(|(name, _)| {
                !name
                    .iter()
                    .copied()
                    .eq("web_upload_url".chars().map(u32::from))
            });
        }
        crate::state_json::write_json(&temporary, &stored)?;
        fs::rename(temporary, &self.settings_path)?;
        Ok(clean)
    }

    pub fn update(&self, updates: &Value) -> Result<Value, Error> {
        let mut current = self.read()?;
        if updates.truth() && !matches!(updates, Value::Object(_)) {
            return Err(Error::Source(format!(
                "'{}' object has no attribute 'items'",
                updates.type_name()
            )));
        }
        if let Value::Object(fields) = updates {
            for (key, value) in fields {
                if let Some(field) = schema::FIELDS
                    .iter()
                    .find(|field| key.iter().copied().eq(field.key.chars().map(u32::from)))
                {
                    set(&mut current, field.key, value.clone())?;
                }
            }
        }
        self.write(&current)
    }
}

#[cfg(test)]
mod upload_default_tests {
    use super::*;

    #[test]
    fn upload_url_is_read_only_in_schema_and_api_and_omitted_from_shared_state() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("web_settings.json");
        let settings = WebSettings::new(&path, &root.path().join("catalog.json"));
        let Value::Array(spec) = settings.client_spec() else {
            panic!("expected a schema")
        };
        let field = spec
            .iter()
            .find(|f| f.get("key").text_eq("web_upload_url"))
            .unwrap();
        assert!(field.get("default").text_eq(crate::nas::BASE));
        let check = |value: Value| assert!(value.get("web_upload_url").text_eq(crate::nas::BASE));
        check(settings.read().unwrap());
        for key in ["web_upload_url", "toss_upload_url"] {
            let legacy = Value::object([
                (key, Value::text("https://old.invalid")),
                ("start_page", Value::text("tools")),
            ]);
            crate::state_json::write_json(&path, &legacy).unwrap();
            check(settings.read().unwrap());
            check(
                settings
                    .update(&Value::object([(key, Value::text("https://new.invalid"))]))
                    .unwrap(),
            );
            check(settings.read().unwrap());
            let stored = Value::parse(&fs::read_to_string(&path).unwrap()).unwrap();
            assert!(stored.get("start_page").text_eq("tools"));
            assert!(!stored.has("web_upload_url") && !stored.has("toss_upload_url"));
        }
    }

    #[test]
    fn cleanup_of_an_earlier_upload_default_preserves_other_keys() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("web_settings.json");
        // A file an earlier build wrote keeps its other keys.
        fs::write(
            &path,
            format!(
                r#"{{"carrot_only":1,"web_upload_url":"{}"}}"#,
                openpilot_web_upload::DEFAULT_WEB_UPLOAD_URL
            ),
        )
        .unwrap();
        forget_stored_upload_default(&path);
        let left = fs::read_to_string(&path).unwrap();
        assert!(
            left.contains("carrot_only") && !left.contains("web_upload_url"),
            "{left}"
        );
        // Startup alone must not rewrite an unknown address in a shared file.
        let custom = r#"{"web_upload_url":"https://old.invalid"}"#;
        fs::write(&path, custom).unwrap();
        forget_stored_upload_default(&path);
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);
    }
}

#[cfg(test)]
mod sound_storage_tests {
    use super::*;

    #[test]
    fn drive_sound_survives_unrelated_updates_without_becoming_a_settings_row() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("web_settings.json");
        let open = || WebSettings::new(&file, &root.path().join("catalog.json"));
        let original = open().read().unwrap();
        assert!(original.get("web_sound_volume").text_eq("1.00"));
        assert!(!original.get("web_sound_enabled").truth());
        for (raw, normalized) in [
            ("0.673", "0.67"),
            ("-0.5", "0.00"),
            ("2", "1.00"),
            ("bad", "1.00"),
            ("NaN", "0.00"),
            ("0.25", "0.25"),
        ] {
            let update = Value::object([
                ("web_sound_enabled", Value::Bool(true)),
                ("web_sound_volume", Value::text(raw)),
            ]);
            let saved = open().update(&update).unwrap();
            assert!(saved.get("web_sound_volume").text_eq(normalized));
        }
        open()
            .update(&Value::object([("web_language", Value::text("ko"))]))
            .unwrap();
        let saved = open().read().unwrap();
        assert!(saved.get("web_sound_enabled").truth());
        assert!(saved.get("web_sound_volume").text_eq("0.25"));
        let Value::Array(spec) = open().client_spec() else {
            panic!("expected a schema")
        };
        assert!(spec
            .iter()
            .all(|item| !item.get("key").text_eq("web_sound_enabled")
                && !item.get("key").text_eq("web_sound_volume")));
    }
}
