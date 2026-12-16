//! Offline replay of `openpilot-plannerd` (`Planner::process` with pinned acados solvers).
//!
//! Reads raw concatenated Cap'n Proto `cereal::Event` messages from stdin until EOF,
//! initializes `Planner` from `initData.params` + `carParams`, maintains `State` matching
//! `plannerd/src/runtime.rs`, and steps `Planner::process` on each polled trigger
//! (`modelV2`, plus `liveTracks` when Hyundai fast-radar is enabled — matching `runtime.rs`).
//! Emits one JSON line per published `longitudinalPlan` to stdout.
//!
//! Usage:
//!   ssikssik_plannerd_replay [--solver DIR] [--trigger poll|model|recorded] < events.capnp > out.jsonl

use capnp::{
    message::{Builder, ReaderOptions},
    serialize,
};
use openpilot_cereal::{
    car_capnp::car_params,
    log_capnp::{
        event,
        longitudinal_plan::{FastLeadReason, LongitudinalPlanSource, PlanningTrigger},
    },
};
use openpilot_messaging::{
    runtime::SubMaster,
    state::{Options, Poll, State},
};
use openpilot_params::Params;
use openpilot_plannerd::{
    config::Config,
    native_parameters::RuntimeParameters,
    platform::Clock,
    runtime::{Output, Planner, SignalInputs, SERVICES},
    Error,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

struct RecordingReader<R> {
    inner: R,
    buf: Vec<u8>,
}

impl<R: Read> Read for RecordingReader<R> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(dst)?;
        self.buf.extend_from_slice(&dst[..n]);
        Ok(n)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TriggerMode {
    Poll,
    ModelOnly,
    Recorded,
}

struct ReplayClock {
    mono_ns: u64,
    wall_s: f64,
}

impl Clock for ReplayClock {
    fn monotonic(&self) -> f64 {
        self.mono_ns as f64 * 1e-9
    }

    fn wall(&self) -> f64 {
        self.wall_s
    }

    fn thread_cpu(&self) -> f64 {
        0.0
    }

    fn message_time(&self) -> Result<u64, Error> {
        Ok(self.mono_ns)
    }
}

#[derive(Default)]
struct CaptureOutput {
    longitudinal_plan: Option<Vec<u8>>,
    noo_stop: Option<Vec<u8>>,
}

impl Output for CaptureOutput {
    fn send(&mut self, name: &'static str, bytes: &[u8]) -> Result<(), Error> {
        match name {
            "longitudinalPlan" => self.longitudinal_plan = Some(bytes.to_vec()),
            "nooStop" => self.noo_stop = Some(bytes.to_vec()),
            _ => {}
        }
        Ok(())
    }

    fn warning(&mut self, _message: String) -> Result<(), Error> {
        Ok(())
    }

    fn info(&mut self, _message: String) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Serialize)]
struct NooStopRow {
    enabled: bool,
    active: bool,
    hold: bool,
    warn: bool,
    fault: bool,
    distance: f32,
    required_decel: f32,
    reason: String,
    light: u8,
    stop_line_distance: f32,
    v_ego: f32,
}

#[derive(Serialize)]
struct ReplayRow {
    mono_ns: u64,
    valid: bool,
    model_mono_time: u64,
    radar_state_mono_time: u64,
    live_tracks_mono_time: u64,
    planning_trigger: &'static str,
    speeds: Vec<f32>,
    speed_0: f32,
    speed_5: f32,
    speed_16: f32,
    speed_min: f32,
    speed_max: f32,
    accels: Vec<f32>,
    accel_0: f32,
    accel_5: f32,
    accel_16: f32,
    accel_min: f32,
    accel_max: f32,
    a_target: f32,
    a_target_base: f32,
    v_target: f32,
    j_target_now: f32,
    cruise_target: f32,
    t_follow: f32,
    desired_distance: f32,
    should_stop: bool,
    has_lead: bool,
    fcw: bool,
    longitudinal_plan_source: &'static str,
    x_state: i32,
    traffic_state: i32,
    my_driving_mode: i32,
    signal_detection_suspended: bool,
    signal_observation_color: u8,
    signal_assist_action: u8,
    fast_lead_track_id: i32,
    fast_lead_mask: u8,
    fast_lead_reason: &'static str,
    stop_dist: f64,
    noo_stop: Option<NooStopRow>,
}

struct ReplayRuntime {
    _temp_dir: TempDir,
    params: RuntimeParameters,
    planner: Planner,
    state: State,
    live_tracks: bool,
    wall_offset_s: f64,
    last_tick_ns: u64,
}

impl ReplayRuntime {
    fn initialize(
        temp_dir: TempDir,
        params: Params,
        config: Config,
        solver_dir: &Path,
        wall_offset_s: f64,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut runtime_params = RuntimeParameters(params.clone());
        let (planner, state) =
            Planner::load_with(config, solver_dir, &mut runtime_params, |options| {
                Ok(State::new(&SERVICES, options)?)
            })?;
        let live_tracks = matches!(planner.options().poll, Poll::Many(_));
        let geometry = SubMaster::detached(
            &["liveCalibration", "roadCameraState", "deviceState"],
            Options::default(),
        )?;
        let planner = planner.with_signal_inputs(SignalInputs {
            params,
            start: temp_dir.path().join("missing_signal_start.json"),
            prepare: temp_dir.path().join("missing_signal_prepare.json"),
            geometry: Some(geometry),
        });
        Ok(Self {
            _temp_dir: temp_dir,
            params: runtime_params,
            planner,
            state,
            live_tracks,
            wall_offset_s,
            last_tick_ns: 0,
        })
    }

    fn step(
        &mut self,
        trigger_ns: u64,
        pending: &mut BTreeMap<&'static str, (u64, Vec<u8>)>,
    ) -> Result<Option<ReplayRow>, Box<dyn std::error::Error>> {
        let max_stamp = pending
            .values()
            .map(|(ts, _)| *ts)
            .fold(trigger_ns, u64::max);
        let tick_ns = max_stamp
            .saturating_add(1_000)
            .max(self.last_tick_ns.saturating_add(1_000));
        self.last_tick_ns = tick_ns;
        let mono_s = tick_ns as f64 * 1e-9;

        let batch: Vec<Vec<u8>> = std::mem::take(pending)
            .into_values()
            .map(|(_, bytes)| bytes)
            .collect();
        self.state.update(mono_s, &batch)?;

        let clock = ReplayClock {
            mono_ns: tick_ns,
            wall_s: mono_s + self.wall_offset_s,
        };
        let mut output = CaptureOutput::default();
        self.planner
            .process(&self.state, &mut self.params, &clock, &mut output)?;

        let Some(lp_bytes) = output.longitudinal_plan.take() else {
            return Ok(None);
        };
        let row = decode_row(
            trigger_ns,
            &lp_bytes,
            output.noo_stop.as_deref(),
            self.planner.carrot.stop_distance,
        )?;
        Ok(Some(row))
    }
}

fn summarize(values: &[f32]) -> (f32, f32, f32, f32, f32) {
    let v0 = values.first().copied().unwrap_or(0.0);
    let v5 = values.get(5).copied().unwrap_or(0.0);
    let v16 = values.get(16).copied().unwrap_or(0.0);
    let mut vmin = f32::INFINITY;
    let mut vmax = f32::NEG_INFINITY;
    for &v in values {
        if v.is_finite() {
            if v < vmin {
                vmin = v;
            }
            if v > vmax {
                vmax = v;
            }
        }
    }
    if !vmin.is_finite() {
        vmin = 0.0;
    }
    if !vmax.is_finite() {
        vmax = 0.0;
    }
    (v0, v5, v16, vmin, vmax)
}

fn source_name(source: LongitudinalPlanSource) -> &'static str {
    match source {
        LongitudinalPlanSource::Cruise => "cruise",
        LongitudinalPlanSource::Lead0 => "lead0",
        LongitudinalPlanSource::Lead1 => "lead1",
        LongitudinalPlanSource::Lead2 => "lead2",
        LongitudinalPlanSource::E2e => "e2e",
    }
}

fn trigger_name(trigger: PlanningTrigger) -> &'static str {
    match trigger {
        PlanningTrigger::ModelV2 => "modelV2",
        PlanningTrigger::LiveTracks => "liveTracks",
    }
}

fn fast_reason_name(reason: FastLeadReason) -> &'static str {
    match reason {
        FastLeadReason::Inactive => "inactive",
        FastLeadReason::Active => "active",
        FastLeadReason::NotRadarLead => "notRadarLead",
        FastLeadReason::SelectionPending => "selectionPending",
        FastLeadReason::SelectionUnstable => "selectionUnstable",
        FastLeadReason::TrackMissing => "trackMissing",
        FastLeadReason::TrackUnmeasured => "trackUnmeasured",
        FastLeadReason::NonFinite => "nonFinite",
        FastLeadReason::InvalidDistance => "invalidDistance",
        FastLeadReason::DistanceDiscontinuity => "distanceDiscontinuity",
        FastLeadReason::VelocityDiscontinuity => "velocityDiscontinuity",
        FastLeadReason::RadarStateInvalid => "radarStateInvalid",
        FastLeadReason::LiveTracksInvalid => "liveTracksInvalid",
        FastLeadReason::SelectionStale => "selectionStale",
    }
}

fn decode_row(
    mono_ns: u64,
    lp_bytes: &[u8],
    noo_bytes: Option<&[u8]>,
    stop_dist: f64,
) -> Result<ReplayRow, Box<dyn std::error::Error>> {
    let msg = serialize::read_message(lp_bytes, ReaderOptions::new())?;
    let ev = msg.get_root::<event::Reader<'_>>()?;
    let valid = ev.get_valid();
    let event::LongitudinalPlan(lp) = ev.which()? else {
        return Err("expected longitudinalPlan publication".into());
    };
    let lp = lp?;
    let speeds: Vec<f32> = lp.get_speeds()?.iter().collect();
    let accels: Vec<f32> = lp.get_accels()?.iter().collect();
    let (speed_0, speed_5, speed_16, speed_min, speed_max) = summarize(&speeds);
    let (accel_0, accel_5, accel_16, accel_min, accel_max) = summarize(&accels);

    let noo_stop = match noo_bytes {
        Some(bytes) => {
            let nmsg = serialize::read_message(bytes, ReaderOptions::new())?;
            let nev = nmsg.get_root::<event::Reader<'_>>()?;
            if let event::NooStop(ns) = nev.which()? {
                let ns = ns?;
                Some(NooStopRow {
                    enabled: ns.get_enabled(),
                    active: ns.get_active(),
                    hold: ns.get_hold(),
                    warn: ns.get_warn(),
                    fault: ns.get_fault(),
                    distance: ns.get_distance(),
                    required_decel: ns.get_required_decel(),
                    reason: ns.get_reason()?.to_str()?.to_owned(),
                    light: ns.get_light(),
                    stop_line_distance: ns.get_stop_line_distance(),
                    v_ego: ns.get_v_ego(),
                })
            } else {
                None
            }
        }
        None => None,
    };

    Ok(ReplayRow {
        mono_ns,
        valid,
        model_mono_time: lp.get_model_mono_time(),
        radar_state_mono_time: lp.get_deprecated().get_radar_state_mono_time(),
        live_tracks_mono_time: lp.get_live_tracks_mono_time(),
        planning_trigger: trigger_name(lp.get_planning_trigger()?),
        speeds,
        speed_0,
        speed_5,
        speed_16,
        speed_min,
        speed_max,
        accels,
        accel_0,
        accel_5,
        accel_16,
        accel_min,
        accel_max,
        a_target: lp.get_a_target(),
        a_target_base: lp.get_a_target_base(),
        v_target: lp.get_v_target_now(),
        j_target_now: lp.get_j_target_now(),
        cruise_target: lp.get_cruise_target(),
        t_follow: lp.get_t_follow(),
        desired_distance: lp.get_desired_distance(),
        should_stop: lp.get_should_stop(),
        has_lead: lp.get_has_lead(),
        fcw: lp.get_fcw(),
        longitudinal_plan_source: source_name(lp.get_longitudinal_plan_source()?),
        x_state: lp.get_x_state(),
        traffic_state: lp.get_traffic_state(),
        my_driving_mode: lp.get_my_driving_mode(),
        signal_detection_suspended: lp.get_signal_detection_suspended(),
        signal_observation_color: lp.get_signal_observation_color(),
        signal_assist_action: lp.get_signal_assist_action(),
        fast_lead_track_id: lp.get_fast_lead_track_id(),
        fast_lead_mask: lp.get_fast_lead_mask(),
        fast_lead_reason: fast_reason_name(lp.get_fast_lead_reason()?),
        stop_dist,
        noo_stop,
    })
}

fn subscribed_topic(which: &event::WhichReader<'_>) -> Option<&'static str> {
    match which {
        event::CarControl(_) => Some("carControl"),
        event::CarState(_) => Some("carState"),
        event::ControlsState(_) => Some("controlsState"),
        event::LiveParameters(_) => Some("liveParameters"),
        event::RadarState(_) => Some("radarState"),
        event::LiveTracks(_) => Some("liveTracks"),
        event::ModelV2(_) => Some("modelV2"),
        event::SelfdriveState(_) => Some("selfdriveState"),
        event::CarrotMan(_) => Some("carrotMan"),
        event::LivePose(_) => Some("livePose"),
        event::CarrotNavi(_) => Some("carrotNavi"),
        event::NooAux(_) => Some("nooAux"),
        _ => None,
    }
}

fn load_params(
    init: openpilot_cereal::log_capnp::init_data::Reader<'_>,
) -> Result<(TempDir, Params), Box<dyn std::error::Error>> {
    let temp_dir = tempfile::tempdir()?;
    let params_dir = temp_dir.path().join("d");
    fs::create_dir_all(&params_dir)?;
    for entry in init.get_params()?.get_entries()?.iter() {
        let Ok(key_reader) = entry.get_key() else {
            continue;
        };
        let Ok(key) = key_reader.to_str() else {
            continue;
        };
        let Some(info) = openpilot_params::metadata(key) else {
            continue;
        };
        if let Ok(value) = entry.get_value() {
            fs::write(params_dir.join(info.name), value)?;
        }
    }
    let params = Params::open(temp_dir.path(), "d")?;
    Ok((temp_dir, params))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut solver_dir = env::var_os("PLANNERD_ACADOS_DIR")
        .or_else(|| env::var_os("PLANNER_ACADOS"))
        .map(PathBuf::from)
        .unwrap_or(env::current_exe()?.with_file_name("plannerd-acados"));
    let mut trigger_mode = TriggerMode::Poll;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                eprintln!(
                    "usage: ssikssik_plannerd_replay [--solver DIR] [--trigger poll|model|recorded]"
                );
                return Ok(());
            }
            "--solver" => {
                solver_dir = PathBuf::from(args.next().ok_or("missing path after --solver")?);
            }
            "--trigger" => {
                trigger_mode = match args.next().as_deref() {
                    Some("poll") => TriggerMode::Poll,
                    Some("model") => TriggerMode::ModelOnly,
                    Some("recorded") => TriggerMode::Recorded,
                    _ => return Err("expected --trigger poll|model|recorded".into()),
                };
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    let mut reader = RecordingReader {
        inner: BufReader::with_capacity(256 * 1024, io::stdin().lock()),
        buf: Vec::with_capacity(128 * 1024),
    };
    let mut out = BufWriter::new(io::stdout().lock());
    let reader_opts = ReaderOptions {
        traversal_limit_in_words: Some(64 * 1024 * 1024),
        nesting_limit: 64,
    };

    let mut init_params: Option<(TempDir, Params)> = None;
    let mut wall_offset_s: f64 = 0.0;
    let mut car_config: Option<Config> = None;
    let mut runtime: Option<ReplayRuntime> = None;
    let mut pending: BTreeMap<&'static str, (u64, Vec<u8>)> = BTreeMap::new();

    loop {
        reader.buf.clear();
        let Some(message) = serialize::try_read_message(&mut reader, reader_opts)? else {
            break;
        };
        let ev = message.get_root::<event::Reader<'_>>()?;
        let mono_ns = ev.get_log_mono_time();
        let Ok(which) = ev.which() else {
            continue;
        };

        match which {
            event::InitData(init) => {
                if runtime.is_none() && init_params.is_none() {
                    let init = init?;
                    let wall_ns = init.get_wall_time_nanos();
                    if wall_ns > 0 {
                        wall_offset_s = (wall_ns as f64 - mono_ns as f64) * 1e-9;
                    }
                    init_params = Some(load_params(init)?);
                    if init_params.is_some() && car_config.is_some() {
                        if let (Some((temp_dir, params)), Some(config)) =
                            (init_params.take(), car_config.take())
                        {
                            runtime = Some(ReplayRuntime::initialize(
                                temp_dir,
                                params,
                                config,
                                &solver_dir,
                                wall_offset_s,
                            )?);
                        }
                    }
                }
                continue;
            }
            event::CarParams(cp) => {
                if runtime.is_none() && car_config.is_none() {
                    let mut cp_builder = Builder::new_default();
                    cp_builder.set_root::<car_params::Owned>(cp?)?;
                    let cp_bytes = serialize::write_message_to_words(&cp_builder);
                    car_config = Some(Config::decode(&cp_bytes)?);
                    if init_params.is_some() && car_config.is_some() {
                        if let (Some((temp_dir, params)), Some(config)) =
                            (init_params.take(), car_config.take())
                        {
                            runtime = Some(ReplayRuntime::initialize(
                                temp_dir,
                                params,
                                config,
                                &solver_dir,
                                wall_offset_s,
                            )?);
                        }
                    }
                }
                continue;
            }
            _ => {}
        }

        if let Some(topic) = subscribed_topic(&which) {
            pending.insert(topic, (mono_ns, reader.buf.clone()));
        }

        let Some(rt) = runtime.as_mut() else {
            continue;
        };
        let should_step = match trigger_mode {
            TriggerMode::Poll => matches!(which, event::ModelV2(_))
                || (rt.live_tracks && matches!(which, event::LiveTracks(_))),
            TriggerMode::ModelOnly => matches!(which, event::ModelV2(_)),
            TriggerMode::Recorded => {
                matches!(which, event::LongitudinalPlan(_) | event::LateralPlan(_))
            }
        };

        if should_step {
            if let Some(row) = rt.step(mono_ns, &mut pending)? {
                serde_json::to_writer(&mut out, &row)?;
                out.write_all(b"\n")?;
            }
        }
    }

    out.flush()?;
    Ok(())
}
