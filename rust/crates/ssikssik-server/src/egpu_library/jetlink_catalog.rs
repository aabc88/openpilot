//! Offroad Jetlink model catalog sync (`openpilot/jetlink_catalog.py`).
//! Keep network I/O out of request handlers, the manager, UI, and modeld.
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const URL: &str =
    "https://raw.githubusercontent.com/ssikssik/ssikssik-jetson/main/models.json";
pub(super) const FILE_NAME: &str = "ssikssik-jetlink-v1.json";
pub(super) const LIMIT: usize = 256 * 1024;
const MAX_ROWS: usize = 512;
const MAX_MODEL_BYTES: u64 = 4_u64 << 30;
pub(super) const REFRESH_SECS: f64 = 6.0 * 3600.0;
pub(super) const RETRY_SECS: f64 = 300.0;
const BEHAVIOR_SOURCE: &str = "ef60867c007aae2da342f84fb5689e2801a1ff9affacecb32acd9f0a89614332";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Addition {
    pub sha: String,
    pub name: String,
    pub size: u64,
    pub export: Option<String>,
}

impl Addition {
    fn same_entry(&self, other: &Self) -> bool {
        self.sha == other.sha
            && self.name == other.name
            && self.size == other.size
            && self.export == other.export
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    path: PathBuf,
    ino: u64,
    mtime_ns: i128,
    len: u64,
}

static CACHE: OnceLock<Mutex<Vec<(CacheKey, Vec<Addition>)>>> = OnceLock::new();

fn is_valid_sha256(sha: &str) -> bool {
    sha.len() == 64
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_export(export: &str) -> bool {
    let Some((left, right)) = export.split_once('/') else {
        return false;
    };
    left.len() == 36
        && left
            .bytes()
            .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (1..=10).contains(&right.len())
        && right.bytes().all(|b| b.is_ascii_digit())
}

/// Matches Python's `str.isprintable()`: allows ASCII space (`' '`) and rejects
/// all Unicode General Category `C` (control, format, surrogate, private use, unassigned)
/// and `Z` (space/line/paragraph separator) code points.
fn is_printable(name: &str) -> bool {
    static NON_PRINTABLE: OnceLock<regex::Regex> = OnceLock::new();
    let re = NON_PRINTABLE.get_or_init(|| {
        regex::Regex::new(r"[\p{C}\p{Z}]").expect("valid unicode general-category regex")
    });
    name.split(' ').all(|part| !re.is_match(part))
}

/// Strict validation matching `openpilot/jetlink_catalog.py:22-60`.
pub(super) fn parse(data: &[u8]) -> Result<Vec<Addition>, &'static str> {
    if data.len() > LIMIT {
        return Err("oversized Jetlink catalog");
    }
    let Value::Array(rows) =
        serde_json::from_slice::<Value>(data).map_err(|_| "invalid Jetlink catalog")?
    else {
        return Err("invalid Jetlink catalog");
    };
    if rows.is_empty() || rows.len() > MAX_ROWS {
        return Err("invalid Jetlink catalog");
    }

    let builtins: HashMap<&str, u64> = openpilot_ssikssik::MODELS
        .iter()
        .map(|m| (m.0, m.2))
        .collect();
    let mut prefixes: HashSet<String> = openpilot_ssikssik::MODELS
        .iter()
        .map(|m| m.0[..16].to_owned())
        .collect();
    prefixes.insert(BEHAVIOR_SOURCE[..16].to_owned());
    prefixes.insert(openpilot_ssikssik::catalog::PARALLAX_SHA[..16].to_owned());
    let mut names: HashSet<String> = openpilot_ssikssik::MODELS
        .iter()
        .map(|m| m.1.to_lowercase())
        .collect();
    names.insert(openpilot_ssikssik::catalog::PARALLAX_NAME.to_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut extra: Vec<Addition> = Vec::new();

    for row in &rows {
        let Some(map) = row.as_object() else {
            return Err("invalid Jetlink model");
        };
        let Some(sha) = map.get("sha").and_then(Value::as_str) else {
            return Err("invalid or duplicate Jetlink hash");
        };
        if !is_valid_sha256(sha) || !seen.insert(sha.to_owned()) {
            return Err("invalid or duplicate Jetlink hash");
        }
        let size_val = map.get("size");
        if let Some(&builtin_size) = builtins.get(sha) {
            if size_val.and_then(Value::as_u64) != Some(builtin_size) {
                return Err("built-in model size changed");
            }
            continue;
        }
        if sha == openpilot_ssikssik::catalog::PARALLAX_SHA {
            if size_val.and_then(Value::as_u64) != Some(openpilot_ssikssik::catalog::PARALLAX_SIZE)
            {
                return Err("built-in model size changed");
            }
            continue;
        }
        // New navigation layouts require client and server support, not just an ONNX.
        if map.get("jetlink").and_then(Value::as_str) != Some("standard-v1") {
            continue;
        }
        let Some(name) = map.get("name").and_then(Value::as_str) else {
            return Err("invalid Jetlink entry");
        };
        let Some(size) = size_val.and_then(Value::as_u64) else {
            return Err("invalid Jetlink entry");
        };
        let name_len = name.chars().count();
        let name_lower = name.to_lowercase();
        if !(1..=64).contains(&name_len)
            || !is_printable(name)
            || name.trim() != name
            || names.contains(&name_lower)
            || name.to_uppercase().starts_with("N16")
            || name
                .chars()
                .any(|c| matches!(c, '<' | '>' | '&' | '"' | '/' | '\\'))
            || prefixes.contains(&sha[..16])
            || size == 0
            || size > MAX_MODEL_BYTES
            || map.contains_key("url")
        {
            return Err("invalid Jetlink entry");
        }
        let export = match map.get("export") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) if is_valid_export(path) => Some(path.clone()),
            _ => return Err("invalid export path"),
        };
        prefixes.insert(sha[..16].to_owned());
        names.insert(name_lower);
        extra.push(Addition {
            sha: sha.to_owned(),
            name: name.to_owned(),
            size,
            export,
        });
    }

    if !builtins.keys().all(|sha| seen.contains(*sha)) {
        return Err("incomplete Jetlink catalog");
    }
    Ok(extra)
}

fn read_cached(path: &Path) -> Result<Vec<Addition>, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    let key = CacheKey {
        path: path.to_path_buf(),
        ino: meta.ino(),
        mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        len: meta.len(),
    };
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(guard) = cache.lock() {
        if let Some((_, entries)) = guard.iter().find(|(k, _)| k == &key) {
            return Ok(entries.clone());
        }
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    file.take((LIMIT + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    let parsed = parse(&data).map_err(str::to_owned)?;
    if let Ok(mut guard) = cache.lock() {
        if let Some(pos) = guard.iter().position(|(k, _)| k == &key) {
            guard[pos].1 = parsed.clone();
        } else {
            if guard.len() >= 2 {
                guard.remove(0);
            }
            guard.push((key, parsed.clone()));
        }
    }
    Ok(parsed)
}

pub(super) fn additions_from(path: &Path) -> Vec<Addition> {
    read_cached(path).unwrap_or_default()
}

fn fetch_url(url: &str) -> Result<Vec<u8>, String> {
    let roots: ureq::tls::RootCerts = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|cert| ureq::tls::Certificate::from_der(cert.as_ref()).to_owned())
        .collect::<Vec<_>>()
        .into();
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(roots).build())
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    Ok(body)
}

fn wall_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub(super) struct Refresher {
    path: PathBuf,
    next_check: f64,
}

impl Refresher {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            next_check: 0.0,
        }
    }

    pub(super) fn refresh(&mut self, parked: impl Fn() -> bool) {
        if let Err(error) =
            self.refresh_with(super::monotonic(), wall_now(), parked, || fetch_url(URL))
        {
            eprintln!("Jetlink catalog update skipped: {error}");
        }
    }

    fn refresh_with(
        &mut self,
        now: f64,
        wall: f64,
        parked: impl Fn() -> bool,
        fetch: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<bool, String> {
        if now < self.next_check || !parked() {
            return Ok(false);
        }
        self.next_check = now + RETRY_SECS;

        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.is_file() {
                if let Some(mtime) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                {
                    let age = wall - mtime;
                    if (0.0..REFRESH_SECS).contains(&age) {
                        read_cached(&self.path)?;
                        self.next_check = now + REFRESH_SECS - age;
                        return Ok(false);
                    }
                }
            }
        }

        let data = fetch()?;
        let extra = parse(&data).map_err(str::to_owned)?;
        // The feed is append-only. A partial publish must not invalidate a saved choice.
        let existing = additions_from(&self.path);
        let extra_by_sha: HashMap<&str, &Addition> =
            extra.iter().map(|row| (row.sha.as_str(), row)).collect();
        if existing.iter().any(|old| {
            extra_by_sha
                .get(old.sha.as_str())
                .is_none_or(|new| !old.same_entry(new))
        }) {
            return Err("Jetlink catalog lost or changed a published model".into());
        }
        if !parked() {
            return Ok(false);
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let folder = tempfile::tempdir_in(parent).map_err(|e| e.to_string())?;
            let tmp = folder
                .path()
                .join(self.path.file_name().unwrap_or_else(|| OsStr::new(FILE_NAME)));
            fs::write(&tmp, &data).map_err(|e| e.to_string())?;
            fs::rename(&tmp, &self.path).map_err(|e| e.to_string())?;
        }
        self.next_check = now + REFRESH_SECS;
        Ok(true)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    pub(crate) fn builtin_rows() -> Vec<Value> {
        openpilot_ssikssik::MODELS
            .iter()
            .map(|&(sha, name, size)| json!({"sha": sha, "name": name, "size": size}))
            .collect()
    }

    pub(crate) fn valid_addition_row(sha: &str, name: &str, export: Option<&str>) -> Value {
        json!({
            "sha": sha,
            "name": name,
            "size": 766_137_036_u64,
            "jetlink": "standard-v1",
            "export": export,
        })
    }

    #[test]
    fn parse_validates_strict_jetlink_catalog_rules() {
        let extra_sha = "11".repeat(32);
        let first_sha = "ff".repeat(32);
        let ignored_sha = "22".repeat(32);
        let export = "3f1a78e6-9a79-4d85-b796-1cd573bd5a3a/32768";

        let mut rows = builtin_rows();
        // Higher SHA precedes lower SHA to verify feed order is preserved (not SHA-sorted).
        rows.push(valid_addition_row(&first_sha, "봄바람 모델 1.0", None));
        rows.push(valid_addition_row(&extra_sha, "Spring Breeze", Some(export)));
        // Unknown jetlink schema version is skipped rather than rejected.
        rows.push(json!({
            "sha": ignored_sha,
            "name": "Future Layout",
            "size": 123,
            "jetlink": "future-v2"
        }));
        let parsed = parse(&serde_json::to_vec(&rows).unwrap()).unwrap();
        assert_eq!(
            parsed,
            vec![
                Addition {
                    sha: first_sha,
                    name: "봄바람 모델 1.0".into(),
                    size: 766_137_036,
                    export: None,
                },
                Addition {
                    sha: extra_sha.clone(),
                    name: "Spring Breeze".into(),
                    size: 766_137_036,
                    export: Some(export.into()),
                },
            ]
        );

        // Oversized payload rejected.
        assert_eq!(parse(&vec![b' '; LIMIT + 1]), Err("oversized Jetlink catalog"));

        // Incomplete built-in set rejected.
        let incomplete = &builtin_rows()[1..];
        assert_eq!(
            parse(&serde_json::to_vec(incomplete).unwrap()),
            Err("incomplete Jetlink catalog")
        );

        // Built-in size mutation rejected.
        let mut bad_builtin = builtin_rows();
        bad_builtin[0]["size"] = json!(123);
        assert_eq!(
            parse(&serde_json::to_vec(&bad_builtin).unwrap()),
            Err("built-in model size changed")
        );

        // Duplicate SHA rejected.
        let mut dup = builtin_rows();
        dup.push(dup[0].clone());
        assert_eq!(
            parse(&serde_json::to_vec(&dup).unwrap()),
            Err("invalid or duplicate Jetlink hash")
        );

        // Reject N16 prefix, forbidden chars, whitespace padding, url field, BEHAVIOR_SOURCE prefix,
        // case-insensitive duplicate name, and invalid export path.
        for (bad_row, expected_err) in [
            (
                valid_addition_row(&extra_sha, "n16 Sneaky", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Bad<Name>", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, " Leading", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Zero\u{200b}Width", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Soft\u{00ad}Hyphen", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Bidi\u{202e}Override", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Bom\u{feff}Char", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Nbsp\u{00a0}Space", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Private\u{e000}Use", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Tab\tName", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Fairy Tale v1.1", None),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(
                    &format!("{}{}", &BEHAVIOR_SOURCE[..16], "0".repeat(48)),
                    "Collision",
                    None,
                ),
                "invalid Jetlink entry",
            ),
            (
                json!({
                    "sha": extra_sha,
                    "name": "HasUrl",
                    "size": 100,
                    "jetlink": "standard-v1",
                    "url": "https://evil.invalid/model.onnx"
                }),
                "invalid Jetlink entry",
            ),
            (
                json!({
                    "sha": extra_sha,
                    "name": "Huge",
                    "size": MAX_MODEL_BYTES + 1,
                    "jetlink": "standard-v1"
                }),
                "invalid Jetlink entry",
            ),
            (
                valid_addition_row(&extra_sha, "Bad Export", Some("../escape/1")),
                "invalid export path",
            ),
            (
                json!({
                    "sha": extra_sha,
                    "name": "Int Export",
                    "size": 100,
                    "jetlink": "standard-v1",
                    "export": 42
                }),
                "invalid export path",
            ),
        ] {
            let mut bad = builtin_rows();
            bad.push(bad_row);
            assert_eq!(
                parse(&serde_json::to_vec(&bad).unwrap()),
                Err(expected_err)
            );
        }
    }

    #[test]
    fn refresher_enforces_parked_gate_retry_ttl_and_append_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut refresher = Refresher::new(path.clone());

        let sha1 = "11".repeat(32);
        let sha2 = "22".repeat(32);
        let mut feed1 = builtin_rows();
        feed1.push(valid_addition_row(&sha1, "New One", None));
        let feed1_bytes = serde_json::to_vec(&feed1).unwrap();

        // Not parked -> skips without calling fetch.
        assert!(!refresher
            .refresh_with(10.0, 1_000_000.0, || false, || panic!("must not fetch"))
            .unwrap());
        assert!(!path.exists());

        // Network error sets 300 s retry backoff.
        assert!(refresher
            .refresh_with(10.0, 1_000_000.0, || true, || Err("offline".into()))
            .is_err());
        assert!(!refresher
            .refresh_with(200.0, 1_000_190.0, || true, || panic!("still in retry"))
            .unwrap());

        // Leaving park mid-fetch skips write without creating the file.
        let calls = Cell::new(0);
        let leaving_park = || {
            let n = calls.get();
            calls.set(n + 1);
            n == 0
        };
        assert!(!refresher
            .refresh_with(310.0, 1_000_300.0, leaving_park, || Ok(feed1_bytes.clone()))
            .unwrap());
        assert!(!path.exists());

        // Successful parked refresh atomically writes the snapshot and sets 6 h TTL.
        assert!(refresher
            .refresh_with(610.0, wall_now(), || true, || Ok(feed1_bytes.clone()))
            .unwrap());
        assert_eq!(additions_from(&path).len(), 1);
        assert_eq!(additions_from(&path)[0].sha, sha1);

        // Fresh existing cache file skips network fetch on a brand-new Refresher.
        let mut fresh = Refresher::new(path.clone());
        assert!(!fresh
            .refresh_with(
                100.0,
                wall_now() + 1.0,
                || true,
                || panic!("fresh cache hit"),
            )
            .unwrap());

        // After 6 h, a feed that drops or alters an existing model is rejected.
        let mut dropped = builtin_rows();
        dropped.push(valid_addition_row(&sha2, "Replacement", None));
        let dropped_bytes = serde_json::to_vec(&dropped).unwrap();
        let err = refresher
            .refresh_with(
                610.0 + REFRESH_SECS + 1.0,
                wall_now() + REFRESH_SECS + 1.0,
                || true,
                || Ok(dropped_bytes),
            )
            .unwrap_err();
        assert!(err.contains("lost or changed"), "{err}");
        assert_eq!(additions_from(&path)[0].sha, sha1);

        // Append-only update keeping sha1 and adding sha2 succeeds after retry window.
        let mut feed2 = feed1.clone();
        feed2.push(valid_addition_row(&sha2, "New Two", None));
        let feed2_bytes = serde_json::to_vec(&feed2).unwrap();
        assert!(refresher
            .refresh_with(
                610.0 + REFRESH_SECS + RETRY_SECS + 2.0,
                wall_now() + REFRESH_SECS + RETRY_SECS + 2.0,
                || true,
                || Ok(feed2_bytes),
            )
            .unwrap());
        let saved = additions_from(&path);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].sha, sha1);
        assert_eq!(saved[1].sha, sha2);
    }

    #[test]
    fn parse_reserves_parallax_and_ignores_matching_parallax_row() {
        use openpilot_ssikssik::catalog::{PARALLAX_NAME, PARALLAX_SHA, PARALLAX_SIZE};
        let mut with_px = builtin_rows();
        with_px.push(json!({
            "sha": PARALLAX_SHA,
            "name": PARALLAX_NAME,
            "size": PARALLAX_SIZE,
            "jetlink": "standard-v1",
        }));
        assert!(parse(&serde_json::to_vec(&with_px).unwrap())
            .unwrap()
            .is_empty());

        let mut wrong_size = builtin_rows();
        wrong_size.push(json!({
            "sha": PARALLAX_SHA,
            "name": PARALLAX_NAME,
            "size": PARALLAX_SIZE + 1,
        }));
        assert_eq!(
            parse(&serde_json::to_vec(&wrong_size).unwrap()),
            Err("built-in model size changed")
        );

        let mut prefix_hit = builtin_rows();
        prefix_hit.push(valid_addition_row(
            &format!("{}{}", &PARALLAX_SHA[..16], "0".repeat(48)),
            "Parallax Prefix Clone",
            None,
        ));
        assert_eq!(
            parse(&serde_json::to_vec(&prefix_hit).unwrap()),
            Err("invalid Jetlink entry")
        );

        let mut name_hit = builtin_rows();
        name_hit.push(valid_addition_row(
            &"99".repeat(32),
            &PARALLAX_NAME.to_lowercase(),
            None,
        ));
        assert_eq!(
            parse(&serde_json::to_vec(&name_hit).unwrap()),
            Err("invalid Jetlink entry")
        );
    }
}
