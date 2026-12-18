//! Dashcam replay timeline builder, manifest/index cache, and service state.
//! Matches `features/dashcam/{replay,replay_index}.py`.
pub mod events;
pub mod http;
pub mod query;
pub mod schema;
pub mod semantics;
pub mod stats;
#[cfg(test)]
mod tests;

use super::{
    paths::{self, Paths},
    report::codec,
    Failure, Service,
};
use crate::{config::Config, Error, Value};
use capnp::{dynamic_value, message::ReaderOptions, serialize};
use events::{insert_event_index_metadata, ReplayEventIndexer};
use num_traits::ToPrimitive;
use openpilot_ssikssik_state::{self as compact, value as cval};
use openpilot_cereal::log_capnp::event;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value as JsonValue};
use stats::ReplayScanStats;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const REPLAY_CACHE_VERSION: i64 = 8;
pub const REPLAY_TIMELINE_VERSION: u16 = 3;
pub const REPLAY_TIMELINE_MAGIC: &[u8; 4] = b"CVR1";
pub const REPLAY_TIMELINE_HEADER_SIZE: usize = 16;
pub const REPLAY_MAX_DURATION_MS: u64 = 3 * 60 * 1000;
const COMPACT_BATCH_WINDOW_MS: u64 = 6;
const RLOG_NAMES: &[&str] = &["rlog.zst", "rlog.bz2", "rlog"];
const INDEX_VERSION: i64 = 2;

fn compact_service_interval(service: &str) -> f64 {
    match service {
        "modelV2" | "longitudinalPlan" | "radarState" | "cameraOdometry" | "livePose"
        | "lateralPlan" => 0.05,
        "carState" => 0.016,
        "controlsState" | "carControl" => 0.03,
        "liveTracks" | "carrotMan" => 0.1,
        "carrotNavi" | "deviceState" | "peripheralState" | "gpsLocationExternal" => 0.5,
        "roadCameraState" | "liveCalibration" | "liveParameters" | "liveTorqueParameters"
        | "liveDelay" => 0.25,
        "selfdriveState" => 0.2,
        _ => 0.05,
    }
}

fn quote_segment(segment: &str) -> String {
    // Python urllib.parse.quote(segment, safe="") leaves A-Za-z0-9_.-~ unencoded.
    const SET: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    utf8_percent_encode(segment, SET).to_string()
}

#[derive(Clone, Debug)]
struct CameraIndex {
    log_mono_ns: u64,
    timestamp_sof_ns: u64,
    frame_id: u64,
    segment_num: i64,
    segment_id: u64,
}

struct ReplaySample {
    service: String,
    log_mono_ns: u64,
    frame_id: Option<u64>,
    frame: Vec<u8>,
}

struct StoredEvent {
    service: String,
    log_mono_ns: u64,
    frame_id: Option<u64>,
    raw_slice: Vec<u8>,
}

pub fn build_replay_timeline_from_bytes(
    raw_log: &[u8],
    expected_segment: i64,
) -> Result<(Vec<u8>, Map<String, JsonValue>), Failure> {
    let compact_services: HashSet<&'static str> = compact::services().collect();
    let mut options = ReaderOptions::new();
    options.traversal_limit_in_words(None);

    // First pass: extract (logMonoTime, offset, len) so we match LogReader(..., sort_by_time=True).
    let mut entries: Vec<(u64, usize, usize)> = Vec::new();
    let mut partial_error: Option<String> = None;
    let mut cursor = raw_log;
    while !cursor.is_empty() {
        let offset = raw_log.len() - cursor.len();
        let message = match serialize::read_message(&mut cursor, options) {
            Ok(msg) => msg,
            Err(err) => {
                partial_error = Some(format!("CapnpError: {err}"));
                break;
            }
        };
        let len = (raw_log.len() - cursor.len()) - offset;
        let mono_ns = message
            .get_root::<event::Reader<'_>>()
            .map(|root| root.get_log_mono_time())
            .unwrap_or(0);
        entries.push((mono_ns, offset, len));
    }
    entries.sort_by_key(|(mono_ns, _, _)| *mono_ns);

    let mut selected_events: HashMap<&'static str, HashMap<u64, StoredEvent>> = HashMap::new();
    for &svc in &compact_services {
        selected_events.insert(svc, HashMap::new());
    }
    let mut camera_indexes: Vec<CameraIndex> = Vec::new();
    let mut scan_stats = ReplayScanStats::default();
    let mut event_indexer = ReplayEventIndexer::default();

    for &(mono_ns, offset, len) in &entries {
        let mut slice = &raw_log[offset..offset + len];
        let Ok(message) = serialize::read_message(&mut slice, options) else {
            continue;
        };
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
        let Ok(service) = name_r.to_str() else {
            continue;
        };
        let payload = dyn_root
            .get(which_field)
            .unwrap_or(dynamic_value::Reader::Void);
        let valid = root.get_valid();

        scan_stats.observe(service, mono_ns, valid, payload);
        event_indexer.ingest(service, mono_ns, valid, payload);

        if service == "qRoadEncodeIdx" {
            let seg_num_val = cval::field(payload, "segmentNum");
            let segment_num = if matches!(seg_num_val, dynamic_value::Reader::Void) {
                -1
            } else {
                cval::integer(seg_num_val) as i64
            };
            camera_indexes.push(CameraIndex {
                log_mono_ns: mono_ns,
                timestamp_sof_ns: cval::integer(cval::field(payload, "timestampSof")).max(0) as u64,
                frame_id: cval::integer(cval::field(payload, "frameId")).max(0) as u64,
                segment_num,
                segment_id: cval::integer(cval::field(payload, "segmentId")).max(0) as u64,
            });
            continue;
        }
        if let Some(&static_svc) = compact_services.get(service) {
            if !valid || mono_ns == 0 {
                continue;
            }
            let interval_ns = ((compact_service_interval(static_svc) * 1_000_000_000.0) as u64).max(1);
            let frame_id = if matches!(static_svc, "modelV2" | "roadCameraState") {
                let raw_id = cval::integer(cval::field(payload, "frameId"));
                (raw_id >= 0).then_some(raw_id as u64)
            } else {
                None
            };
            selected_events
                .entry(static_svc)
                .or_default()
                .insert(
                    mono_ns / interval_ns,
                    StoredEvent {
                        service: static_svc.to_owned(),
                        log_mono_ns: mono_ns,
                        frame_id,
                        raw_slice: raw_log[offset..offset + len].to_vec(),
                    },
                );
        }
    }

    if let Some(err) = partial_error {
        scan_stats.mark_partial(&err);
    }

    let matching: Vec<CameraIndex> = camera_indexes
        .iter()
        .filter(|item| item.segment_num == expected_segment)
        .cloned()
        .collect();
    let mut selected_indexes = if matching.is_empty() {
        camera_indexes
    } else {
        matching
    };
    selected_indexes.sort_by_key(|item| (item.segment_id, item.log_mono_ns));

    let (base_log_mono_ns, timestamp_base_ns) = if let Some(first) = selected_indexes.first() {
        (first.log_mono_ns, first.timestamp_sof_ns)
    } else {
        let min_time = selected_events
            .values()
            .flat_map(|bucket_map| bucket_map.values().map(|e| e.log_mono_ns))
            .min();
        let Some(min_time) = min_time else {
            return Err(Error::Source("rlog has no ssikssik Vision display data".into()).into());
        };
        (min_time, 0)
    };

    let mut frame_video_time_ms: HashMap<u64, u64> = HashMap::new();
    let mut camera_duration_ms = 0u64;
    for item in &selected_indexes {
        let video_time_ms = if timestamp_base_ns > 0 && item.timestamp_sof_ns >= timestamp_base_ns {
            ((item.timestamp_sof_ns - timestamp_base_ns) as f64 / 1_000_000.0).round() as i64
        } else {
            (((item.log_mono_ns as i128) - (base_log_mono_ns as i128)) as f64 / 1_000_000.0).round()
                as i64
        };
        if video_time_ms >= 0 && (video_time_ms as u64) <= REPLAY_MAX_DURATION_MS {
            let ms = video_time_ms as u64;
            frame_video_time_ms.insert(item.frame_id, ms);
            if ms > camera_duration_ms {
                camera_duration_ms = ms;
            }
        }
    }

    let mut ordered_events: Vec<StoredEvent> = selected_events
        .into_values()
        .flat_map(|m| m.into_values())
        .collect();
    ordered_events.sort_by_key(|e| e.log_mono_ns);

    let mut sequences: HashMap<String, u16> = HashMap::new();
    let mut samples: Vec<ReplaySample> = Vec::with_capacity(ordered_events.len());
    let mut service_counts: BTreeMap<String, u64> = BTreeMap::new();

    for ev in ordered_events {
        let next_seq = sequences
            .get(&ev.service)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        let frame = compact::encode(&ev.service, &ev.raw_slice, next_seq)
            .map_err(|err| Error::Source(err.to_string()))?;
        sequences.insert(ev.service.clone(), next_seq);
        *service_counts.entry(ev.service.clone()).or_insert(0) += 1;
        samples.push(ReplaySample {
            service: ev.service,
            log_mono_ns: ev.log_mono_ns,
            frame_id: ev.frame_id,
            frame,
        });
    }

    // Group samples into COMPACT_BATCH_WINDOW_MS buckets preserving insertion/move-to-end order.
    let mut batches: BTreeMap<u64, Vec<(String, u64, Vec<u8>)>> = BTreeMap::new();
    let mut last_sample_ms = 0u64;
    for sample in samples {
        let mut video_time_ms =
            (((sample.log_mono_ns as i128) - (base_log_mono_ns as i128)) as f64 / 1_000_000.0)
                .round() as i64;
        if let Some(fid) = sample.frame_id {
            if let Some(&mapped) = frame_video_time_ms.get(&fid) {
                video_time_ms = mapped as i64;
            }
        }
        let video_time_ms = video_time_ms.clamp(0, REPLAY_MAX_DURATION_MS as i64) as u64;
        if video_time_ms > last_sample_ms {
            last_sample_ms = video_time_ms;
        }
        let bucket = video_time_ms / COMPACT_BATCH_WINDOW_MS;
        let pending = batches.entry(bucket).or_default();
        if let Some(pos) = pending.iter().position(|(svc, _, _)| *svc == sample.service) {
            pending.remove(pos);
        }
        pending.push((sample.service, video_time_ms, sample.frame));
    }

    let duration_ms = camera_duration_ms.max(last_sample_ms);
    let event_index = event_indexer.finalize(base_log_mono_ns, duration_ms);

    let mut records: Vec<(u32, Vec<u8>)> = Vec::with_capacity(batches.len());
    for (_, pending) in batches {
        let record_time_ms = pending.iter().map(|(_, t, _)| *t).max().unwrap_or(0) as u32;
        let payload = compact::batch(pending.into_iter().map(|(_, _, frame)| frame));
        records.push((record_time_ms, payload));
    }

    let mut out = Vec::with_capacity(REPLAY_TIMELINE_HEADER_SIZE + records.len() * 64);
    out.extend_from_slice(REPLAY_TIMELINE_MAGIC);
    out.extend_from_slice(&REPLAY_TIMELINE_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(duration_ms as u32).to_le_bytes());
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    for (time_ms, payload) in &records {
        out.extend_from_slice(&time_ms.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
    }

    let mut metadata = Map::new();
    metadata.insert("durationMs".into(), json!(duration_ms));
    metadata.insert("recordCount".into(), json!(records.len()));
    metadata.insert(
        "sampleCount".into(),
        json!(service_counts.values().sum::<u64>()),
    );
    metadata.insert("services".into(), json!(service_counts));
    metadata.insert("cameraFrameCount".into(), json!(selected_indexes.len()));
    metadata.insert(
        "syncMode".into(),
        json!(if frame_video_time_ms.is_empty() {
            "log-time"
        } else {
            "camera-frame"
        }),
    );
    insert_event_index_metadata(&mut metadata, event_index);
    scan_stats.insert_metadata(&mut metadata);
    Ok((out, metadata))
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), Failure> {
    let temp = path.with_extension(format!(
        "{}.{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("dat"),
        std::process::id()
    ));
    fs::write(&temp, data).map_err(|error| crate::state::io_error(error, &temp))?;
    fs::rename(&temp, path).map_err(|error| crate::state::io_error(error, path))?;
    Ok(())
}

pub struct Replay {
    pub(super) paths: Paths,
    segment_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(super) query_slot: query::QuerySlot,
}

impl Replay {
    pub fn original(service: &Service, config: &Config) -> Arc<Self> {
        Self::for_test(
            service.root.clone(),
            config
                .state
                .parent()
                .unwrap_or(&config.state)
                .join("cache/dashcam"),
        )
    }

    pub fn for_test(root: PathBuf, cache: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            paths: Paths::new(root, cache),
            segment_locks: Mutex::new(HashMap::new()),
            query_slot: query::QuerySlot::default(),
        })
    }

    fn segment_lock(&self, segment: &str) -> Result<Arc<Mutex<()>>, Failure> {
        let mut map = self
            .segment_locks
            .lock()
            .map_err(|_| Error::Source("replay lock table poisoned".into()))?;
        if let Some(lock) = map.get(segment) {
            return Ok(Arc::clone(lock));
        }
        if map.len() > 128 {
            map.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        let lock = Arc::new(Mutex::new(()));
        map.insert(segment.to_owned(), Arc::clone(&lock));
        Ok(lock)
    }

    pub(super) fn rlog_source(&self, segment: &str) -> Result<(PathBuf, &'static str), Failure> {
        let seg_val = Value::text(segment);
        let dir = self.paths.segment_dir(&seg_val)?;
        for &name in RLOG_NAMES {
            let candidate = dir.join(name);
            if fs::metadata(&candidate).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
                return Ok((candidate, name));
            }
        }
        Err(Failure::http(404, "rlog not found"))
    }

    fn source_fingerprint(path: &Path) -> Result<String, Failure> {
        let meta = fs::symlink_metadata(path)
            .map_err(|error| crate::state::io_error(error, path))?;
        let mtime_ns =
            i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        Ok(format!("{REPLAY_CACHE_VERSION}:{}:{mtime_ns}", meta.size()))
    }

    fn read_cached_manifest(
        manifest_path: &Path,
        fingerprint: &str,
        timeline_path: &Path,
    ) -> Option<Map<String, JsonValue>> {
        let text = fs::read_to_string(manifest_path).ok()?;
        let manifest: Map<String, JsonValue> = serde_json::from_str(&text).ok()?;
        if manifest.get("fingerprint").and_then(JsonValue::as_str) != Some(fingerprint) {
            return None;
        }
        let timeline_size = fs::metadata(timeline_path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())?;
        if timeline_size <= REPLAY_TIMELINE_HEADER_SIZE as u64 {
            return None;
        }
        Some(manifest)
    }

    fn index_path(&self, segment: &str) -> Result<PathBuf, Failure> {
        self.paths
            .cache_path("replay_index", &Value::text(segment), ".json")
    }

    fn update_index(&self, segment: &str, manifest: &Map<String, JsonValue>) {
        let Ok(path) = self.index_path(segment) else {
            return;
        };
        let mut entry = Map::new();
        entry.insert("indexVersion".into(), json!(INDEX_VERSION));
        entry.insert("segment".into(), json!(segment));
        for key in [
            "fingerprint",
            "source",
            "recordedSchema",
            "rawDurationMs",
            "rawEventCount",
            "rawValidEventCount",
            "rawInvalidEventCount",
            "rawParseStatus",
            "rawParseError",
            "syncMode",
            "rawServiceStats",
        ] {
            if let Some(val) = manifest.get(key) {
                entry.insert(key.into(), val.clone());
            }
        }
        for (key, val) in manifest {
            if key.starts_with("raw") {
                entry.entry(key.clone()).or_insert_with(|| val.clone());
            }
        }
        if let Ok(encoded) = serde_json::to_vec(&entry) {
            let _ = atomic_write(&path, &encoded);
        }
    }

    pub fn indexed_segment_stats(
        &self,
        segment: &str,
        fingerprint: &str,
    ) -> Option<Map<String, JsonValue>> {
        let path = self.index_path(segment).ok()?;
        let text = fs::read_to_string(path).ok()?;
        let mut entry: Map<String, JsonValue> = serde_json::from_str(&text).ok()?;
        if entry.get("indexVersion").and_then(JsonValue::as_i64) != Some(INDEX_VERSION) {
            return None;
        }
        if !fingerprint.is_empty()
            && entry.get("fingerprint").and_then(JsonValue::as_str) != Some(fingerprint)
        {
            return None;
        }
        entry.remove("indexVersion");
        Some(entry)
    }

    pub fn prepare_replay(
        &self,
        raw_segment: &str,
    ) -> Result<(Map<String, JsonValue>, PathBuf), Failure> {
        let seg_val = paths::safe_segment(&Value::text(raw_segment))?;
        let segment = seg_val.string().map_err(Error::from)?;
        let (rlog_path, rlog_name) = self.rlog_source(&segment)?;
        let fingerprint = Self::source_fingerprint(&rlog_path)?;
        let timeline_path = self.paths.cache_path("replay", &seg_val, ".cvr")?;
        let manifest_path = self.paths.cache_path("replay", &seg_val, ".json")?;

        let lock = self.segment_lock(&segment)?;
        let _guard = lock
            .lock()
            .map_err(|_| Error::Source("replay segment lock poisoned".into()))?;

        if let Some(cached) =
            Self::read_cached_manifest(&manifest_path, &fingerprint, &timeline_path)
        {
            if self.indexed_segment_stats(&segment, &fingerprint).is_none() {
                self.update_index(&segment, &cached);
            }
            return Ok((cached, timeline_path));
        }

        let raw = codec::decompress(&rlog_path)
            .map_err(|error| crate::state::io_error(error, &rlog_path))?;
        let expected_segment = paths::segment_index(&seg_val).to_i64().unwrap_or(0);
        let (timeline, metadata) = build_replay_timeline_from_bytes(&raw, expected_segment)?;
        atomic_write(&timeline_path, &timeline)?;

        let encoded_seg = quote_segment(&segment);
        let mut manifest = Map::new();
        manifest.insert("ok".into(), json!(true));
        manifest.insert("version".into(), json!(REPLAY_CACHE_VERSION));
        manifest.insert("segment".into(), json!(segment));
        manifest.insert("source".into(), json!(rlog_name));
        manifest.insert("fingerprint".into(), json!(fingerprint));
        manifest.insert(
            "videoUrl".into(),
            json!(format!("/api/dashcam/video/{encoded_seg}")),
        );
        manifest.insert(
            "thumbnailUrl".into(),
            json!(format!("/api/dashcam/thumbnail/{encoded_seg}")),
        );
        manifest.insert(
            "timelineUrl".into(),
            json!(format!("/api/dashcam/replay/{encoded_seg}/timeline")),
        );
        manifest.insert("timelineBytes".into(), json!(timeline.len()));
        for (k, v) in metadata {
            manifest.insert(k, v);
        }

        let encoded_manifest = serde_json::to_vec(&manifest)
            .map_err(|err| Error::Source(err.to_string()))?;
        atomic_write(&manifest_path, &encoded_manifest)?;
        self.update_index(&segment, &manifest);
        Ok((manifest, timeline_path))
    }
}
