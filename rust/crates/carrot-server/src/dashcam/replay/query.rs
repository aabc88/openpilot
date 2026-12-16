//! Dynamic field query & snapshot evaluation matching `features/dashcam/replay_query.py`.
use super::semantics::sequence_like as semantic_sequence_like;
use crate::dashcam::report::codec;
use capnp::{dynamic_struct, dynamic_value, message::ReaderOptions, serialize};
use openpilot_cereal::log_capnp::event;
use serde_json::{json, Map, Value as JsonValue};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Condvar, Mutex,
    },
    time::{Duration, Instant},
};

pub const QUERY_CACHE_VERSION: i64 = 4;
const MAX_QUANTILE_VALUES: usize = 50_000;
const MAX_CACHE_FILES: usize = 96;
const MAX_CACHE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SNAPSHOT_DEPTH: usize = 8;
const MAX_SNAPSHOT_LIST_ITEMS: usize = 80;
const MAX_SNAPSHOT_OBJECT_ITEMS: usize = 240;
const MAX_SNAPSHOT_TEXT_CHARS: usize = 512;
const SENSITIVE_PREFIXES: &[&str] = &[
    "route-location",
    "biometric",
    "audio",
    "potential-sensitive",
    "vehicle-identifier",
];

#[derive(Debug)]
pub enum QueryError {
    Cancelled,
    BadRequest(String),
    Io(String),
}

pub struct QuerySlot {
    busy: Mutex<bool>,
    ready: Condvar,
}

impl Default for QuerySlot {
    fn default() -> Self {
        Self {
            busy: Mutex::new(false),
            ready: Condvar::new(),
        }
    }
}

pub struct QueryPermit<'a> {
    slot: &'a QuerySlot,
}

impl Drop for QueryPermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.slot.busy.lock() {
            *busy = false;
            self.slot.ready.notify_one();
        }
    }
}

impl QuerySlot {
    pub fn acquire(&self, cancel: &AtomicBool) -> Result<QueryPermit<'_>, QueryError> {
        let mut busy = self
            .busy
            .lock()
            .map_err(|_| QueryError::Io("query slot lock poisoned".into()))?;
        while *busy {
            if cancel.load(Ordering::Relaxed) {
                return Err(QueryError::Cancelled);
            }
            let (guard, _) = self
                .ready
                .wait_timeout(busy, Duration::from_millis(50))
                .map_err(|_| QueryError::Io("query slot lock poisoned".into()))?;
            busy = guard;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(QueryError::Cancelled);
        }
        *busy = true;
        Ok(QueryPermit { slot: self })
    }
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn sha256_prefix16(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(&digest[..8])
}

fn redacted_text(value: &str) -> JsonValue {
    let encoded = value.as_bytes();
    json!({
        "length": value.chars().count(),
        "bytes": encoded.len(),
        "hash": sha256_prefix16(encoded),
    })
}

fn is_sensitive(privacy: &str) -> bool {
    SENSITIVE_PREFIXES
        .iter()
        .any(|prefix| privacy.starts_with(prefix))
}

#[derive(Clone, Debug)]
struct Token {
    name: String,
    expand: bool,
}

fn parse_components(service: &str, path: &str) -> Result<(bool, Vec<Token>), QueryError> {
    let raw = path.trim();
    if raw == service {
        return Ok((false, Vec::new()));
    }
    let root_list_prefix = format!("{service}[]");
    let dot_prefix = format!("{service}.");
    let (root_list, rest) = if let Some(rest) = raw.strip_prefix(&root_list_prefix) {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix(&dot_prefix) {
        (false, rest)
    } else {
        return Err(QueryError::BadRequest(
            "field path does not belong to service".into(),
        ));
    };
    let rest = rest.trim_start_matches('.');
    let mut tokens = Vec::new();
    if !rest.is_empty() {
        for part in rest.split('.') {
            let (name, expand) = if let Some(stripped) = part.strip_suffix("[]") {
                (stripped, true)
            } else {
                (part, false)
            };
            if name.is_empty() || name.starts_with('_') {
                return Err(QueryError::BadRequest("bad field path".into()));
            }
            tokens.push(Token {
                name: name.to_owned(),
                expand,
            });
        }
    }
    Ok((root_list, tokens))
}

#[derive(Clone, Debug)]
enum Extracted {
    Bool(bool),
    Int64(i64),
    UInt64(u64),
    Float(f64),
    Text(String),
    Binary(Vec<u8>),
    Enum(String),
    Object { keys: usize },
    List { length: usize },
    Void,
}

fn dynamic_to_extracted(value: dynamic_value::Reader<'_>) -> Extracted {
    match value {
        dynamic_value::Reader::Void => Extracted::Void,
        dynamic_value::Reader::Bool(v) => Extracted::Bool(v),
        dynamic_value::Reader::Int8(v) => Extracted::Int64(i64::from(v)),
        dynamic_value::Reader::Int16(v) => Extracted::Int64(i64::from(v)),
        dynamic_value::Reader::Int32(v) => Extracted::Int64(i64::from(v)),
        dynamic_value::Reader::Int64(v) => Extracted::Int64(v),
        dynamic_value::Reader::UInt8(v) => Extracted::UInt64(u64::from(v)),
        dynamic_value::Reader::UInt16(v) => Extracted::UInt64(u64::from(v)),
        dynamic_value::Reader::UInt32(v) => Extracted::UInt64(u64::from(v)),
        dynamic_value::Reader::UInt64(v) => Extracted::UInt64(v),
        dynamic_value::Reader::Float32(v) => Extracted::Float(f64::from(v)),
        dynamic_value::Reader::Float64(v) => Extracted::Float(v),
        dynamic_value::Reader::Text(v) => {
            Extracted::Text(String::from_utf8_lossy(v.as_bytes()).into_owned())
        }
        dynamic_value::Reader::Data(v) => Extracted::Binary(v.to_vec()),
        dynamic_value::Reader::Enum(v) => {
            let name = match v.get_enumerant() {
                Ok(Some(enumerant)) => enumerant
                    .get_proto()
                    .get_name()
                    .ok()
                    .and_then(|n| n.to_str().ok())
                    .unwrap_or("")
                    .to_owned(),
                _ => v.get_value().to_string(),
            };
            Extracted::Enum(name)
        }
        dynamic_value::Reader::Struct(s) => {
            let keys = s.get_schema().get_fields().map(|f| f.len() as usize).unwrap_or(0);
            Extracted::Object { keys }
        }
        dynamic_value::Reader::List(l) => Extracted::List {
            length: l.len() as usize,
        },
        dynamic_value::Reader::AnyPointer(_) | dynamic_value::Reader::Capability(_) => {
            Extracted::Void
        }
    }
}

fn extract_recursive(
    value: dynamic_value::Reader<'_>,
    tokens: &[Token],
    out: &mut Vec<Extracted>,
) {
    if tokens.is_empty() {
        out.push(dynamic_to_extracted(value));
        return;
    }
    let dynamic_value::Reader::Struct(s) = value else {
        return;
    };
    let Ok(child) = s.get_named(&tokens[0].name) else {
        return;
    };
    if tokens[0].expand {
        if let dynamic_value::Reader::List(list) = child {
            for idx in 0..list.len() {
                if let Ok(item) = list.get(idx) {
                    extract_recursive(item, &tokens[1..], out);
                }
            }
        }
    } else {
        extract_recursive(child, &tokens[1..], out);
    }
}

fn extract_values(
    payload: dynamic_value::Reader<'_>,
    root_list: bool,
    tokens: &[Token],
) -> Vec<Extracted> {
    let mut out = Vec::new();
    if root_list {
        if let dynamic_value::Reader::List(list) = payload {
            for idx in 0..list.len() {
                if let Ok(item) = list.get(idx) {
                    extract_recursive(item, tokens, &mut out);
                }
            }
        }
    } else {
        extract_recursive(payload, tokens, &mut out);
    }
    out
}

fn scalar_repr(value: &Extracted) -> (&'static str, JsonValue) {
    match value {
        Extracted::Bool(b) => ("bool", json!(b)),
        Extracted::Int64(v) => ("number", json!(*v as f64)),
        Extracted::UInt64(v) => ("number", json!(*v as f64)),
        Extracted::Float(v) => {
            if v.is_finite() {
                ("number", json!(v))
            } else {
                ("nonfinite", json!(v.to_string()))
            }
        }
        Extracted::Binary(bytes) => (
            "binary",
            json!({
                "length": bytes.len(),
                "hash": sha256_prefix16(bytes),
            }),
        ),
        Extracted::Text(s) | Extracted::Enum(s) => ("text", json!(s)),
        Extracted::Object { keys } => ("object", json!({ "keys": keys })),
        Extracted::List { length } => ("list", json!({ "length": length })),
        Extracted::Void => ("text", json!("None")),
    }
}

fn exact_int128(value: &Extracted) -> Option<i128> {
    match value {
        Extracted::Int64(v) => Some(i128::from(*v)),
        Extracted::UInt64(v) => Some(i128::from(*v)),
        _ => None,
    }
}

/// Deterministic xorshift64* PRNG for reservoir sampling.
struct ReservoirRng(u64);

impl ReservoirRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn randrange(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }
}

struct NumericStats {
    count: usize,
    invalid_count: usize,
    minimum: f64,
    maximum: f64,
    mean: f64,
    m2: f64,
    sum_squares: f64,
    nonzero_count: usize,
    reservoir: Vec<f64>,
    rng: ReservoirRng,
}

impl Default for NumericStats {
    fn default() -> Self {
        Self {
            count: 0,
            invalid_count: 0,
            minimum: f64::INFINITY,
            maximum: f64::NEG_INFINITY,
            mean: 0.0,
            m2: 0.0,
            sum_squares: 0.0,
            nonzero_count: 0,
            reservoir: Vec::new(),
            rng: ReservoirRng::new(0xCA7707),
        }
    }
}

impl NumericStats {
    fn observe(&mut self, value: f64, valid: bool) {
        self.count += 1;
        if !valid {
            self.invalid_count += 1;
        }
        if value < self.minimum {
            self.minimum = value;
        }
        if value > self.maximum {
            self.maximum = value;
        }
        let delta = value - self.mean;
        self.mean += delta / self.count as f64;
        self.m2 += delta * (value - self.mean);
        self.sum_squares += value * value;
        if value != 0.0 {
            self.nonzero_count += 1;
        }
        if self.reservoir.len() < MAX_QUANTILE_VALUES {
            self.reservoir.push(value);
        } else {
            let index = self.rng.randrange(self.count);
            if index < MAX_QUANTILE_VALUES {
                self.reservoir[index] = value;
            }
        }
    }

    fn as_map(&self, redact: bool) -> Map<String, JsonValue> {
        let mut map = Map::new();
        if self.count == 0 {
            map.insert("count".into(), json!(0));
            map.insert("invalidCount".into(), json!(0));
            return map;
        }
        let mut ordered = self.reservoir.clone();
        ordered.sort_by(|a, b| a.total_cmp(b));
        let percentile = |ratio: f64| -> f64 {
            let idx = ((ordered.len() - 1) as f64 * ratio)
                .round()
                .clamp(0.0, (ordered.len() - 1) as f64) as usize;
            ordered[idx]
        };
        map.insert("count".into(), json!(self.count));
        map.insert("invalidCount".into(), json!(self.invalid_count));
        map.insert("nonDefaultCount".into(), json!(self.nonzero_count));
        map.insert("sampledForQuantiles".into(), json!(ordered.len()));
        if !redact {
            map.insert("min".into(), json!(self.minimum));
            map.insert("max".into(), json!(self.maximum));
            map.insert("mean".into(), json!(self.mean));
            map.insert("stddev".into(), json!((self.m2 / self.count as f64).max(0.0).sqrt()));
            map.insert("rms".into(), json!((self.sum_squares / self.count as f64).max(0.0).sqrt()));
            map.insert("p01".into(), json!(percentile(0.01)));
            map.insert("p05".into(), json!(percentile(0.05)));
            map.insert("p50".into(), json!(percentile(0.50)));
            map.insert("p95".into(), json!(percentile(0.95)));
            map.insert("p99".into(), json!(percentile(0.99)));
            if self.minimum == self.maximum {
                map.insert(
                    "histogram".into(),
                    json!({
                        "sampledCount": ordered.len(),
                        "bins": [{
                            "min": self.minimum,
                            "max": self.maximum,
                            "count": ordered.len(),
                        }],
                    }),
                );
            } else {
                let bin_count = ((ordered.len() as f64).sqrt().round() as usize).clamp(4, 16);
                let width = (self.maximum - self.minimum) / bin_count as f64;
                let mut counts = vec![0usize; bin_count];
                for &val in &ordered {
                    let idx = (((val - self.minimum) / width).floor() as isize)
                        .clamp(0, (bin_count - 1) as isize) as usize;
                    counts[idx] += 1;
                }
                let bins: Vec<JsonValue> = counts
                    .into_iter()
                    .enumerate()
                    .map(|(index, count)| {
                        json!({
                            "min": self.minimum + index as f64 * width,
                            "max": self.minimum + (index + 1) as f64 * width,
                            "count": count,
                        })
                    })
                    .collect();
                map.insert(
                    "histogram".into(),
                    json!({
                        "sampledCount": ordered.len(),
                        "bins": bins,
                    }),
                );
            }
        }
        map
    }
}

struct Integer64Stats {
    count: usize,
    invalid_count: usize,
    nonzero_count: usize,
    minimum: Option<i128>,
    maximum: Option<i128>,
    total: i128,
    reservoir: Vec<i128>,
    rng: ReservoirRng,
}

impl Default for Integer64Stats {
    fn default() -> Self {
        Self {
            count: 0,
            invalid_count: 0,
            nonzero_count: 0,
            minimum: None,
            maximum: None,
            total: 0,
            reservoir: Vec::new(),
            rng: ReservoirRng::new(0x64CA_7707),
        }
    }
}

impl Integer64Stats {
    fn observe(&mut self, value: i128, valid: bool) {
        self.count += 1;
        if !valid {
            self.invalid_count += 1;
        }
        if value != 0 {
            self.nonzero_count += 1;
        }
        self.minimum = Some(self.minimum.map_or(value, |m| m.min(value)));
        self.maximum = Some(self.maximum.map_or(value, |m| m.max(value)));
        self.total = self.total.saturating_add(value);
        if self.reservoir.len() < MAX_QUANTILE_VALUES {
            self.reservoir.push(value);
        } else {
            let index = self.rng.randrange(self.count);
            if index < MAX_QUANTILE_VALUES {
                self.reservoir[index] = value;
            }
        }
    }

    fn as_map(&self, redact: bool) -> Map<String, JsonValue> {
        let mut map = Map::new();
        if self.count == 0 {
            map.insert("count".into(), json!(0));
            map.insert("invalidCount".into(), json!(0));
            return map;
        }
        let mut ordered = self.reservoir.clone();
        ordered.sort_unstable();
        let percentile = |ratio: f64| -> String {
            let idx = ((ordered.len() - 1) as f64 * ratio)
                .round()
                .clamp(0.0, (ordered.len() - 1) as f64) as usize;
            ordered[idx].to_string()
        };
        map.insert("count".into(), json!(self.count));
        map.insert("invalidCount".into(), json!(self.invalid_count));
        map.insert("nonDefaultCount".into(), json!(self.nonzero_count));
        map.insert("sampledForQuantiles".into(), json!(ordered.len()));
        if !redact {
            map.insert(
                "min".into(),
                json!(self.minimum.unwrap_or(0).to_string()),
            );
            map.insert(
                "max".into(),
                json!(self.maximum.unwrap_or(0).to_string()),
            );
            let mean_str = format_i128_mean(self.total, self.count as i128);
            map.insert("mean".into(), json!(mean_str));
            map.insert("p01".into(), json!(percentile(0.01)));
            map.insert("p05".into(), json!(percentile(0.05)));
            map.insert("p50".into(), json!(percentile(0.50)));
            map.insert("p95".into(), json!(percentile(0.95)));
            map.insert("p99".into(), json!(percentile(0.99)));
        }
        map
    }
}

fn format_i128_mean(total: i128, count: i128) -> String {
    if count <= 0 {
        return "0".into();
    }
    let neg = total < 0;
    let abs = total.unsigned_abs();
    let denom = count as u128;
    let whole = abs / denom;
    let rem = abs % denom;
    let sign = if neg && (whole > 0 || rem > 0) {
        "-"
    } else {
        ""
    };
    if rem == 0 {
        return format!("{sign}{whole}");
    }
    // 6 decimal digits trimmed of trailing zeros.
    let frac = (rem.saturating_mul(1_000_000) + denom / 2) / denom;
    let frac_str = format!("{frac:06}");
    let trimmed = frac_str.trim_end_matches('0');
    if trimmed.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{trimmed}")
    }
}

fn minmax_downsample(points: &[JsonValue], limit: usize) -> Vec<JsonValue> {
    if points.len() <= limit {
        return points.to_vec();
    }
    if limit < 4 {
        let mut out = vec![points[0].clone(), points[points.len() - 1].clone()];
        out.truncate(limit);
        return out;
    }
    let mut result = Vec::with_capacity(limit);
    result.push(points[0].clone());
    let interior = &points[1..points.len() - 1];
    let bucket_count = ((limit - 2) / 2).max(1);
    for bucket in 0..bucket_count {
        let start = (bucket * interior.len()) / bucket_count;
        let end = (((bucket + 1) * interior.len()) / bucket_count).max(start + 1);
        let slice = &interior[start..end.min(interior.len())];
        if slice.is_empty() {
            continue;
        }
        let mut low = &slice[0];
        let mut high = &slice[0];
        let mut low_val = low.get("value").and_then(JsonValue::as_f64).unwrap_or(0.0);
        let mut high_val = low_val;
        for item in &slice[1..] {
            let v = item.get("value").and_then(JsonValue::as_f64).unwrap_or(0.0);
            if v < low_val {
                low = item;
                low_val = v;
            }
            if v > high_val {
                high = item;
                high_val = v;
            }
        }
        let low_t = low.get("timeMs").and_then(JsonValue::as_f64).unwrap_or(0.0);
        let high_t = high.get("timeMs").and_then(JsonValue::as_f64).unwrap_or(0.0);
        if low_t <= high_t {
            result.push(low.clone());
            result.push(high.clone());
        } else {
            result.push(high.clone());
            result.push(low.clone());
        }
    }
    result.push(points[points.len() - 1].clone());
    result.truncate(limit);
    result
}

fn canonical_json(value: &JsonValue) -> String {
    match value {
        JsonValue::Object(map) => {
            let mut entries: Vec<(&String, &JsonValue)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut out = String::from("{");
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push_str(": ");
                out.push_str(&canonical_json(v));
            }
            out.push('}');
            out
        }
        JsonValue::Array(items) => {
            let mut out = String::from("[");
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&canonical_json(v));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".into()),
    }
}

fn snapshot_dynamic(
    value: dynamic_value::Reader<'_>,
    path: &str,
    field_map: &HashMap<&str, &JsonValue>,
    include_sensitive: bool,
    depth: usize,
) -> JsonValue {
    if depth >= MAX_SNAPSHOT_DEPTH {
        return json!({ "truncated": true, "reason": "depth" });
    }
    match value {
        dynamic_value::Reader::Struct(s) => snapshot_struct(s, path, field_map, include_sensitive, depth),
        dynamic_value::Reader::List(list) => {
            let list_path = if path.ends_with("[]") {
                path.to_owned()
            } else {
                format!("{path}[]")
            };
            let total = list.len() as usize;
            let mut items = Vec::with_capacity(total.min(MAX_SNAPSHOT_LIST_ITEMS + 1));
            for idx in 0..total.min(MAX_SNAPSHOT_LIST_ITEMS) {
                if let Ok(elem) = list.get(idx as u32) {
                    items.push(snapshot_dynamic(
                        elem,
                        &list_path,
                        field_map,
                        include_sensitive,
                        depth + 1,
                    ));
                }
            }
            if total > MAX_SNAPSHOT_LIST_ITEMS {
                items.push(json!({
                    "truncated": true,
                    "remainingItems": total - MAX_SNAPSHOT_LIST_ITEMS,
                }));
            }
            JsonValue::Array(items)
        }
        other => snapshot_leaf(&dynamic_to_extracted(other), path, field_map, include_sensitive),
    }
}

fn snapshot_struct(
    s: dynamic_struct::Reader<'_>,
    path: &str,
    field_map: &HashMap<&str, &JsonValue>,
    include_sensitive: bool,
    depth: usize,
) -> JsonValue {
    let schema = s.get_schema();
    let mut result = Map::new();
    let mut emitted = 0usize;
    let mut skipped = 0usize;

    // Non-union fields first, plus active union variant if any.
    let mut fields_to_emit = Vec::new();
    if let Ok(non_union) = schema.get_non_union_fields() {
        for field in non_union.iter() {
            fields_to_emit.push(field);
        }
    }
    if let Ok(Some(active)) = s.which() {
        fields_to_emit.push(active);
    }
    fields_to_emit.sort_by_key(|f| f.get_proto().get_code_order());

    for field in fields_to_emit {
        let Ok(name_r) = field.get_proto().get_name() else {
            continue;
        };
        let Ok(name) = name_r.to_str() else {
            continue;
        };
        if emitted >= MAX_SNAPSHOT_OBJECT_ITEMS {
            skipped += 1;
            continue;
        }
        let child_path = if path.is_empty() {
            name.to_owned()
        } else {
            format!("{path}.{name}")
        };
        if let Ok(child) = s.get(field) {
            result.insert(
                name.to_owned(),
                snapshot_dynamic(child, &child_path, field_map, include_sensitive, depth + 1),
            );
            emitted += 1;
        }
    }
    if skipped > 0 {
        result.insert("__truncatedItems".into(), json!(skipped));
    }
    JsonValue::Object(result)
}

fn snapshot_leaf(
    value: &Extracted,
    path: &str,
    field_map: &HashMap<&str, &JsonValue>,
    include_sensitive: bool,
) -> JsonValue {
    let alt_path = format!("{path}[]");
    let meta = field_map
        .get(path)
        .or_else(|| field_map.get(alt_path.as_str()))
        .copied();
    let privacy = meta
        .and_then(|m| m.get("privacy"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let meta_type = meta
        .and_then(|m| m.get("type"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    if is_sensitive(privacy) && !include_sensitive {
        return match value {
            Extracted::Text(s) | Extracted::Enum(s) => {
                let mut m = match redacted_text(s) {
                    JsonValue::Object(m) => m,
                    _ => Map::new(),
                };
                m.insert("redacted".into(), json!(true));
                JsonValue::Object(m)
            }
            Extracted::Binary(bytes) => json!({
                "redacted": true,
                "kind": "binary",
                "length": bytes.len(),
                "hash": sha256_prefix16(bytes),
            }),
            _ => json!({
                "redacted": true,
                "type": if meta_type.is_empty() { "value" } else { meta_type },
            }),
        };
    }
    if matches!(
        meta_type.to_ascii_lowercase().as_str(),
        "int64" | "uint64"
    ) {
        if let Some(int_val) = exact_int128(value) {
            return json!(int_val.to_string());
        }
    }
    if let Extracted::Text(s) = value {
        let char_count = s.chars().count();
        if char_count > MAX_SNAPSHOT_TEXT_CHARS {
            let truncated: String = s.chars().take(MAX_SNAPSHOT_TEXT_CHARS).collect();
            return json!({
                "text": truncated,
                "length": char_count,
                "truncated": true,
            });
        }
    }
    scalar_repr(value).1
}

#[allow(clippy::too_many_arguments)]
pub fn query_field_bytes(
    raw_log: &[u8],
    service: &str,
    path: &str,
    base_mono_ns: u64,
    field_meta: &JsonValue,
    max_points: usize,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    include_sensitive: bool,
    cancel: &AtomicBool,
) -> Result<Map<String, JsonValue>, QueryError> {
    let max_points = max_points.clamp(50, 3000);
    let (root_list, tokens) = parse_components(service, path)?;
    let privacy = field_meta
        .get("privacy")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let redact = !include_sensitive && is_sensitive(privacy);
    let sequence_like = field_meta
        .get("sequenceLike")
        .and_then(JsonValue::as_bool)
        .unwrap_or_else(|| semantic_sequence_like(path));
    let field_type = field_meta
        .get("type")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let exact_integer = matches!(
        field_type.as_str(),
        "int64" | "uint64" | "list<int64>" | "list<uint64>"
    );

    let mut numeric = NumericStats::default();
    let mut integer64 = Integer64Stats::default();
    let mut raw_numeric_points: Vec<JsonValue> = Vec::new();
    let mut transitions: Vec<JsonValue> = Vec::new();
    let mut value_counts: HashMap<String, usize> = HashMap::new();
    let mut state_durations_ms: HashMap<String, f64> = HashMap::new();
    let mut state_transitions: HashMap<String, usize> = HashMap::new();

    let mut event_count = 0usize;
    let mut matching_event_count = 0usize;
    let mut extracted_value_count = 0usize;
    let mut invalid_event_count = 0usize;
    let mut missing_value_count = 0usize;
    let mut list_lengths: Vec<usize> = Vec::new();
    let mut value_lengths: Vec<usize> = Vec::new();
    let mut nonfinite_count = 0usize;
    let mut last_signature: Option<String> = None;
    let mut transition_sample_count = 0usize;
    let mut last_state_signature: Option<String> = None;
    let mut last_state_time_ms: Option<f64> = None;
    let mut last_numeric_time_ms: Option<f64> = None;
    let mut last_numeric_value: Option<f64> = None;
    let mut weighted_total = 0.0f64;
    let mut weighted_duration_ms = 0.0f64;
    let mut max_abs_delta = 0.0f64;
    let mut max_abs_rate = 0.0f64;
    let mut increasing_count = 0usize;
    let mut decreasing_count = 0usize;
    let mut duplicate_count = 0usize;
    let mut backwards_count = 0usize;
    let mut last_integer_value: Option<i128> = None;
    let mut integer_duplicate_count = 0usize;
    let mut integer_backwards_count = 0usize;
    let mut integer_max_step: u128 = 0;
    let mut value_kind = "unknown".to_owned();
    let mut parse_status = "complete".to_owned();
    let mut parse_error = String::new();

    let mut cursor = raw_log;
    let mut options = ReaderOptions::new();
    options.traversal_limit_in_words(None);

    while !cursor.is_empty() {
        if event_count % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(QueryError::Cancelled);
        }
        let message = match serialize::read_message(&mut cursor, options) {
            Ok(msg) => msg,
            Err(err) => {
                parse_status = "partial".into();
                parse_error = format!("CapnpError: {}", err.to_string().replace('\n', " "))
                    .chars()
                    .take(320)
                    .collect();
                break;
            }
        };
        event_count += 1;
        let Ok(root) = message.get_root::<event::Reader<'_>>() else {
            continue;
        };
        let dynamic_value::Reader::Struct(dyn_root) = root.into() else {
            continue;
        };
        let Ok(Some(which_field)) = dyn_root.which() else {
            continue;
        };
        let Ok(name_r) = which_field.get_proto().get_name() else {
            continue;
        };
        let Ok(event_service) = name_r.to_str() else {
            continue;
        };
        if event_service != service {
            continue;
        }
        let mono_ns = root.get_log_mono_time();
        let time_ms = if base_mono_ns > 0 {
            ((mono_ns as i128) - (base_mono_ns as i128)) as f64 / 1_000_000.0
        } else {
            0.0
        };
        if start_ms.is_some_and(|s| time_ms < s) {
            continue;
        }
        if end_ms.is_some_and(|e| time_ms > e) {
            continue;
        }
        matching_event_count += 1;
        let valid = root.get_valid();
        if !valid {
            invalid_event_count += 1;
        }
        let values = match dyn_root.get(which_field) {
            Ok(payload) => extract_values(payload, root_list, &tokens),
            Err(_) => Vec::new(),
        };
        if values.is_empty() {
            if path.contains("[]") {
                list_lengths.push(0);
            }
            missing_value_count += 1;
            continue;
        }
        if path.contains("[]") {
            list_lengths.push(values.len());
        }
        extracted_value_count += values.len();

        if exact_integer && values.iter().all(|v| exact_int128(v).is_some()) {
            let integers: Vec<i128> = values.iter().filter_map(exact_int128).collect();
            value_kind = if integers.len() > 1 || path.contains("[]") {
                "integer64-list".into()
            } else {
                "integer64".into()
            };
            for &v in &integers {
                integer64.observe(v, valid);
            }
            if redact {
                continue;
            }
            let display_value = if integers.len() == 1 {
                let current = integers[0];
                if let Some(prev) = last_integer_value {
                    if current == prev {
                        integer_duplicate_count += 1;
                    }
                    if current < prev {
                        integer_backwards_count += 1;
                    }
                    let step = current.abs_diff(prev);
                    if step > integer_max_step {
                        integer_max_step = step;
                    }
                }
                last_integer_value = Some(current);
                json!(current.to_string())
            } else {
                let min_v = integers.iter().copied().min().unwrap_or(0);
                let max_v = integers.iter().copied().max().unwrap_or(0);
                json!({
                    "length": integers.len(),
                    "min": min_v.to_string(),
                    "max": max_v.to_string(),
                })
            };
            let signature = canonical_json(&display_value);
            if last_signature.as_deref() != Some(&signature) {
                transition_sample_count += 1;
                if transitions.len() < 6000 {
                    transitions.push(json!({
                        "timeMs": round3(time_ms),
                        "value": display_value,
                        "valid": valid,
                    }));
                }
                last_signature = Some(signature);
            }
            continue;
        }

        let normalized: Vec<(&'static str, JsonValue)> = values.iter().map(scalar_repr).collect();
        let kinds: BTreeSet<&'static str> = normalized.iter().map(|(k, _)| *k).collect();
        if kinds.iter().all(|k| matches!(*k, "number" | "nonfinite")) {
            value_kind = if values.len() > 1 || path.contains("[]") {
                "number-list".into()
            } else {
                "number".into()
            };
            let mut finite = Vec::new();
            for (kind, val) in &normalized {
                if *kind == "number" {
                    if let Some(f) = val.as_f64() {
                        finite.push(f);
                    }
                } else {
                    nonfinite_count += 1;
                }
            }
            for &v in &finite {
                numeric.observe(v, valid);
            }
            if !finite.is_empty() {
                let representative = if finite.len() == 1 {
                    finite[0]
                } else {
                    finite.iter().sum::<f64>() / finite.len() as f64
                };
                if let (Some(prev_t), Some(prev_v)) = (last_numeric_time_ms, last_numeric_value) {
                    if time_ms >= prev_t {
                        let delta_ms = time_ms - prev_t;
                        if delta_ms > 0.0 {
                            weighted_total += prev_v * delta_ms;
                            weighted_duration_ms += delta_ms;
                            let delta = representative - prev_v;
                            let abs_delta = delta.abs();
                            if abs_delta > max_abs_delta {
                                max_abs_delta = abs_delta;
                            }
                            let abs_rate = abs_delta * 1000.0 / delta_ms;
                            if abs_rate > max_abs_rate {
                                max_abs_rate = abs_rate;
                            }
                            if delta > 0.0 {
                                increasing_count += 1;
                            } else if delta < 0.0 {
                                decreasing_count += 1;
                            }
                        }
                        if sequence_like {
                            if representative == prev_v {
                                duplicate_count += 1;
                            }
                            if representative < prev_v {
                                backwards_count += 1;
                            }
                        }
                    }
                }
                last_numeric_time_ms = Some(time_ms);
                last_numeric_value = Some(representative);
                if !redact {
                    if finite.len() == 1 {
                        raw_numeric_points.push(json!({
                            "timeMs": round3(time_ms),
                            "value": finite[0],
                            "valid": valid,
                        }));
                    } else {
                        let min_v = finite.iter().copied().fold(f64::INFINITY, f64::min);
                        let max_v = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                        raw_numeric_points.push(json!({
                            "timeMs": round3(time_ms),
                            "value": representative,
                            "min": min_v,
                            "max": max_v,
                            "length": finite.len(),
                            "valid": valid,
                        }));
                    }
                }
            }
            continue;
        }

        value_kind = if kinds.len() == 1 {
            (*kinds.iter().next().unwrap()).to_owned()
        } else {
            "mixed".into()
        };
        let display_value = if normalized.len() > 1 {
            json!({
                "length": normalized.len(),
                "kinds": kinds.into_iter().collect::<Vec<_>>(),
            })
        } else {
            let (kind, val) = &normalized[0];
            if *kind == "text" {
                let s = val.as_str().unwrap_or("");
                value_lengths.push(s.chars().count());
                if redact {
                    redacted_text(s)
                } else {
                    val.clone()
                }
            } else if *kind == "binary" {
                let len = val.get("length").and_then(JsonValue::as_u64).unwrap_or(0) as usize;
                value_lengths.push(len);
                val.clone()
            } else {
                val.clone()
            }
        };
        let signature = canonical_json(&display_value);
        *value_counts.entry(signature.clone()).or_insert(0) += 1;
        if let (Some(prev_sig), Some(prev_t)) = (last_state_signature.as_ref(), last_state_time_ms) {
            if time_ms >= prev_t {
                *state_durations_ms.entry(prev_sig.clone()).or_insert(0.0) += time_ms - prev_t;
                if *prev_sig != signature {
                    *state_transitions
                        .entry(format!("{prev_sig}->{signature}"))
                        .or_insert(0) += 1;
                }
            }
        }
        last_state_signature = Some(signature.clone());
        last_state_time_ms = Some(time_ms);
        if last_signature.as_deref() != Some(&signature) {
            transition_sample_count += 1;
            if transitions.len() < 6000 {
                transitions.push(json!({
                    "timeMs": round3(time_ms),
                    "value": display_value,
                    "valid": valid,
                }));
            }
            last_signature = Some(signature);
        }
    }

    if event_count == 0 && cancel.load(Ordering::Relaxed) {
        return Err(QueryError::Cancelled);
    }

    let mut stats = Map::new();
    stats.insert("eventCount".into(), json!(event_count));
    stats.insert("matchingEventCount".into(), json!(matching_event_count));
    stats.insert("extractedValueCount".into(), json!(extracted_value_count));
    stats.insert("invalidEventCount".into(), json!(invalid_event_count));
    stats.insert("missingValueCount".into(), json!(missing_value_count));
    stats.insert("nonfiniteCount".into(), json!(nonfinite_count));

    if numeric.count > 0 {
        let mut n = numeric.as_map(redact);
        if !redact {
            n.insert(
                "timeWeightedMean".into(),
                json!(if weighted_duration_ms > 0.0 {
                    weighted_total / weighted_duration_ms
                } else {
                    numeric.mean
                }),
            );
            n.insert("weightedDurationMs".into(), json!(weighted_duration_ms));
            n.insert("maxAbsDelta".into(), json!(max_abs_delta));
            n.insert("maxAbsRatePerSecond".into(), json!(max_abs_rate));
            n.insert("increasingCount".into(), json!(increasing_count));
            n.insert("decreasingCount".into(), json!(decreasing_count));
            if sequence_like {
                n.insert(
                    "sequenceQuality".into(),
                    json!({
                        "duplicateCount": duplicate_count,
                        "backwardsCount": backwards_count,
                    }),
                );
            }
        }
        stats.insert("numeric".into(), JsonValue::Object(n));
    }

    if integer64.count > 0 {
        let mut i = integer64.as_map(redact);
        if !redact {
            i.insert(
                "sequenceQuality".into(),
                json!({
                    "duplicateCount": integer_duplicate_count,
                    "backwardsCount": integer_backwards_count,
                    "maxStep": integer_max_step.to_string(),
                }),
            );
        }
        stats.insert("integer64".into(), JsonValue::Object(i));
    }

    if !list_lengths.is_empty() {
        let min_l = *list_lengths.iter().min().unwrap_or(&0);
        let max_l = *list_lengths.iter().max().unwrap_or(&0);
        let sum_l: usize = list_lengths.iter().sum();
        stats.insert(
            "listLength".into(),
            json!({
                "count": list_lengths.len(),
                "min": min_l,
                "max": max_l,
                "mean": sum_l as f64 / list_lengths.len() as f64,
            }),
        );
    }

    if !value_counts.is_empty() {
        stats.insert("distinctValueCount".into(), json!(value_counts.len()));
        let mut top_counts: Vec<(&String, &usize)> = value_counts.iter().collect();
        top_counts.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        stats.insert(
            "topValueCounts".into(),
            JsonValue::Array(
                top_counts
                    .into_iter()
                    .take(20)
                    .map(|(sig, count)| {
                        let s: String = sig.chars().take(240).collect();
                        json!({ "signature": s, "count": count })
                    })
                    .collect(),
            ),
        );
        let mut top_durations: Vec<(&String, &f64)> = state_durations_ms.iter().collect();
        top_durations.sort_by(|a, b| b.1.total_cmp(a.1).then_with(|| a.0.cmp(b.0)));
        stats.insert(
            "stateDurationsMs".into(),
            JsonValue::Array(
                top_durations
                    .into_iter()
                    .take(20)
                    .map(|(sig, dur)| {
                        let s: String = sig.chars().take(240).collect();
                        json!({ "signature": s, "durationMs": round3(*dur) })
                    })
                    .collect(),
            ),
        );
        let mut top_trans: Vec<(&String, &usize)> = state_transitions.iter().collect();
        top_trans.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        stats.insert(
            "stateTransitions".into(),
            JsonValue::Array(
                top_trans
                    .into_iter()
                    .take(40)
                    .map(|(tr, count)| {
                        let s: String = tr.chars().take(480).collect();
                        json!({ "transition": s, "count": count })
                    })
                    .collect(),
            ),
        );
    }

    if !value_lengths.is_empty() {
        let min_l = *value_lengths.iter().min().unwrap_or(&0);
        let max_l = *value_lengths.iter().max().unwrap_or(&0);
        let sum_l: usize = value_lengths.iter().sum();
        stats.insert(
            "valueLength".into(),
            json!({
                "count": value_lengths.len(),
                "min": min_l,
                "max": max_l,
                "mean": sum_l as f64 / value_lengths.len() as f64,
            }),
        );
    }

    let (series, raw_series_count, returned_series_count, downsample) =
        if !raw_numeric_points.is_empty() {
            let ds = if raw_numeric_points.len() > max_points {
                "minmax-envelope"
            } else {
                "none"
            };
            let s = minmax_downsample(&raw_numeric_points, max_points);
            let ret = s.len();
            (s, raw_numeric_points.len(), ret, ds)
        } else {
            let ds = if transition_sample_count > max_points {
                "state-transition-cap"
            } else {
                "none"
            };
            let ret = transitions.len().min(max_points);
            let s = transitions.into_iter().take(max_points).collect();
            (s, transition_sample_count, ret, ds)
        };

    let mut out = Map::new();
    out.insert("service".into(), json!(service));
    out.insert("field".into(), field_meta.clone());
    out.insert("kind".into(), json!(value_kind));
    out.insert("redacted".into(), json!(redact));
    out.insert("stats".into(), JsonValue::Object(stats));
    out.insert("series".into(), JsonValue::Array(series));
    out.insert("rawSeriesCount".into(), json!(raw_series_count));
    out.insert("returnedSeriesCount".into(), json!(returned_series_count));
    out.insert("downsample".into(), json!(downsample));
    out.insert("parseStatus".into(), json!(parse_status));
    out.insert("parseError".into(), json!(parse_error));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn query_snapshot_bytes(
    raw_log: &[u8],
    service: &str,
    target_ms: f64,
    base_mono_ns: u64,
    fields: &[JsonValue],
    include_sensitive: bool,
    cancel: &AtomicBool,
) -> Result<Map<String, JsonValue>, QueryError> {
    let mut cursor = raw_log;
    let mut options = ReaderOptions::new();
    options.traversal_limit_in_words(None);

    let mut event_count = 0usize;
    let mut matching_event_count = 0usize;
    let mut best_slice: Option<&[u8]> = None;
    let mut best_time_ms = 0.0f64;
    let mut best_distance_ms = f64::INFINITY;
    let mut parse_status = "complete".to_owned();
    let mut parse_error = String::new();

    while !cursor.is_empty() {
        if event_count % 256 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(QueryError::Cancelled);
        }
        let start = cursor;
        let message = match serialize::read_message(&mut cursor, options) {
            Ok(msg) => msg,
            Err(err) => {
                parse_status = "partial".into();
                parse_error = format!("CapnpError: {}", err.to_string().replace('\n', " "))
                    .chars()
                    .take(320)
                    .collect();
                break;
            }
        };
        let consumed = start.len() - cursor.len();
        let slice = &start[..consumed];
        event_count += 1;
        let Ok(root) = message.get_root::<event::Reader<'_>>() else {
            continue;
        };
        let dynamic_value::Reader::Struct(dyn_root) = root.into() else {
            continue;
        };
        let Ok(Some(which_field)) = dyn_root.which() else {
            continue;
        };
        let Ok(name_r) = which_field.get_proto().get_name() else {
            continue;
        };
        let Ok(event_service) = name_r.to_str() else {
            continue;
        };
        if event_service != service {
            continue;
        }
        matching_event_count += 1;
        let mono_ns = root.get_log_mono_time();
        let time_ms = if base_mono_ns > 0 {
            ((mono_ns as i128) - (base_mono_ns as i128)) as f64 / 1_000_000.0
        } else {
            0.0
        };
        let distance_ms = (time_ms - target_ms).abs();
        if distance_ms < best_distance_ms {
            best_slice = Some(slice);
            best_time_ms = time_ms;
            best_distance_ms = distance_ms;
        }
    }

    if event_count == 0 && cancel.load(Ordering::Relaxed) {
        return Err(QueryError::Cancelled);
    }

    let Some(best_bytes) = best_slice else {
        let mut out = Map::new();
        out.insert("service".into(), json!(service));
        out.insert("found".into(), json!(false));
        out.insert("eventCount".into(), json!(event_count));
        out.insert("matchingEventCount".into(), json!(matching_event_count));
        out.insert("parseStatus".into(), json!(parse_status));
        out.insert("parseError".into(), json!(parse_error));
        return Ok(out);
    };

    let mut slice = best_bytes;
    let message = serialize::read_message(&mut slice, options)
        .map_err(|err| QueryError::Io(err.to_string()))?;
    let root = message
        .get_root::<event::Reader<'_>>()
        .map_err(|err| QueryError::Io(err.to_string()))?;
    let mono_ns = root.get_log_mono_time();
    let valid = root.get_valid();
    let dynamic_value::Reader::Struct(dyn_root) = root.into() else {
        return Err(QueryError::Io("Event is not a struct".into()));
    };
    let payload = dyn_root
        .get_named(service)
        .unwrap_or(dynamic_value::Reader::Void);
    let field_map: HashMap<&str, &JsonValue> = fields
        .iter()
        .filter_map(|f| f.get("path").and_then(JsonValue::as_str).map(|p| (p, f)))
        .collect();
    let snapshot = snapshot_dynamic(payload, service, &field_map, include_sensitive, 0);

    let mut out = Map::new();
    out.insert("service".into(), json!(service));
    out.insert("found".into(), json!(true));
    out.insert("targetMs".into(), json!(round3(target_ms)));
    out.insert("timeMs".into(), json!(round3(best_time_ms)));
    out.insert("distanceMs".into(), json!(round3(best_distance_ms)));
    out.insert("logMonoTimeNanos".into(), json!(mono_ns.to_string()));
    out.insert("valid".into(), json!(valid));
    out.insert("eventCount".into(), json!(event_count));
    out.insert("matchingEventCount".into(), json!(matching_event_count));
    out.insert("snapshot".into(), snapshot);
    out.insert("parseStatus".into(), json!(parse_status));
    out.insert("parseError".into(), json!(parse_error));
    Ok(out)
}

fn cache_file_path(
    cache_root: &Path,
    segment: &str,
    fingerprint: &str,
    service: &str,
    path: &str,
    max_points: usize,
    field_meta: &JsonValue,
) -> Result<PathBuf, QueryError> {
    let key = json!([
        QUERY_CACHE_VERSION,
        segment,
        fingerprint,
        service,
        path,
        max_points,
        field_meta.get("type").and_then(JsonValue::as_str).unwrap_or(""),
        field_meta.get("privacy").and_then(JsonValue::as_str).unwrap_or(""),
        field_meta.get("semanticVersion").and_then(JsonValue::as_i64).unwrap_or(0),
        field_meta.get("statisticsVersion").and_then(JsonValue::as_i64).unwrap_or(0),
        field_meta.get("statisticsPolicy").and_then(JsonValue::as_str).unwrap_or(""),
        field_meta.get("sequenceLike").and_then(JsonValue::as_bool) == Some(true),
    ]);
    let serialized = serde_json::to_string(&key).unwrap_or_default();
    let token = hex::encode(&Sha256::digest(serialized.as_bytes())[..12]);
    let dir = cache_root.join("replay_field");
    fs::create_dir_all(&dir).map_err(|err| QueryError::Io(err.to_string()))?;
    Ok(dir.join(format!("{token}.json")))
}

fn read_query_cache(path: &Path, fingerprint: &str) -> Option<Map<String, JsonValue>> {
    let text = fs::read_to_string(path).ok()?;
    let mut map = serde_json::from_str::<Map<String, JsonValue>>(&text).ok()?;
    if map.get("fingerprint").and_then(JsonValue::as_str) != Some(fingerprint)
        || map.get("cacheVersion").and_then(JsonValue::as_i64) != Some(QUERY_CACHE_VERSION)
    {
        return None;
    }
    map.insert("cacheHit".into(), json!(true));
    Some(map)
}

fn prune_cache(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((path, meta.len(), meta.modified().unwrap_or(std::time::UNIX_EPOCH)))
        })
        .collect();
    files.sort_by(|a, b| b.2.cmp(&a.2));
    let mut total = 0u64;
    for (index, (path, size, _)) in files.into_iter().enumerate() {
        total = total.saturating_add(size);
        if index >= MAX_CACHE_FILES || total > MAX_CACHE_BYTES {
            let _ = fs::remove_file(path);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn query_field_file(
    slot: &QuerySlot,
    cache_root: &Path,
    rlog_path: &Path,
    segment: &str,
    fingerprint: &str,
    service: &str,
    path: &str,
    base_mono_ns: u64,
    field_meta: &JsonValue,
    max_points: usize,
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    include_sensitive: bool,
    cancel: &AtomicBool,
) -> Result<Map<String, JsonValue>, QueryError> {
    let use_cache = !include_sensitive && start_ms.is_none() && end_ms.is_none();
    let cache_file = cache_file_path(
        cache_root,
        segment,
        fingerprint,
        service,
        path,
        max_points,
        field_meta,
    )?;
    if use_cache {
        if let Some(cached) = read_query_cache(&cache_file, fingerprint) {
            return Ok(cached);
        }
    }

    let _permit = slot.acquire(cancel)?;
    if use_cache {
        if let Some(cached) = read_query_cache(&cache_file, fingerprint) {
            return Ok(cached);
        }
    }

    let started = Instant::now();
    let raw = codec::decompress(rlog_path).map_err(|err| QueryError::Io(err.to_string()))?;
    let mut result = query_field_bytes(
        &raw,
        service,
        path,
        base_mono_ns,
        field_meta,
        max_points,
        start_ms,
        end_ms,
        include_sensitive,
        cancel,
    )?;
    result.insert("cacheVersion".into(), json!(QUERY_CACHE_VERSION));
    result.insert("fingerprint".into(), json!(fingerprint));
    result.insert("segment".into(), json!(segment));
    result.insert(
        "elapsedMs".into(),
        json!(round2(started.elapsed().as_secs_f64() * 1000.0)),
    );
    result.insert("cacheHit".into(), json!(false));

    if use_cache {
        let temp = cache_file.with_extension(format!("{}.tmp", std::process::id()));
        if let Ok(encoded) = serde_json::to_vec(&result) {
            if fs::write(&temp, encoded).is_ok() {
                if fs::rename(&temp, &cache_file).is_ok() {
                    if let Some(dir) = cache_file.parent() {
                        prune_cache(dir);
                    }
                } else {
                    let _ = fs::remove_file(&temp);
                }
            }
        }
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn query_snapshot_file(
    slot: &QuerySlot,
    rlog_path: &Path,
    service: &str,
    target_ms: f64,
    base_mono_ns: u64,
    fields: &[JsonValue],
    include_sensitive: bool,
    cancel: &AtomicBool,
) -> Result<Map<String, JsonValue>, QueryError> {
    let _permit = slot.acquire(cancel)?;
    let started = Instant::now();
    let raw = codec::decompress(rlog_path).map_err(|err| QueryError::Io(err.to_string()))?;
    let mut result = query_snapshot_bytes(
        &raw,
        service,
        target_ms,
        base_mono_ns,
        fields,
        include_sensitive,
        cancel,
    )?;
    result.insert(
        "elapsedMs".into(),
        json!(round2(started.elapsed().as_secs_f64() * 1000.0)),
    );
    Ok(result)
}
