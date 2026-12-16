//! Offline selfdrived log replay harness.
//!
//! Reads a binary stream of raw Cap'n Proto `log::event::Reader` messages from stdin,
//! initializes `openpilot_selfdrived::controller::Controller` from the first `initData`
//! and `carParams` events, updates `openpilot_messaging::state::State` with conflated
//! subscribed topics between `carState` ticks, steps `Controller::step` on each `carState`,
//! and emits one compact JSON line per stepped frame to stdout.

use capnp::{
    dynamic_value,
    message::ReaderOptions,
    serialize,
};
use openpilot_cereal::log_capnp::{
    event,
    init_data::DeviceType,
    onroad_event::EventName,
    selfdrive_state::{AlertSize, AlertStatus, OpenpilotState},
};
use openpilot_logging::Fields;
use openpilot_logmessaged::{JsonValue, JsonView};
use openpilot_messaging::state::State;
use openpilot_msgq::VisionStream;
use openpilot_selfdrived::{
    callbacks::{self, AlertParams},
    car_specific::CarSpecificParams,
    controller::{
        car_frame::CarFrame,
        config::{Config, Mode},
        effects::{Effects, Personality, Publications},
        param_conversion, Controller, Error,
    },
    events::Catalog,
};
use openpilot_ui_framework::multilang::Multilang;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    env,
    io::{self, BufReader, BufWriter, Cursor, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

struct Cli {
    replay_mode: bool,
    translations: Option<PathBuf>,
    device_type: Option<String>,
    branch: Option<String>,
    min_car_mono_ns: u64,
}

impl Cli {
    fn parse() -> Result<Option<Self>, String> {
        let mut cli = Self {
            replay_mode: false,
            translations: None,
            device_type: None,
            branch: None,
            min_car_mono_ns: 0,
        };
        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!(
                        "ssikssik_selfdrived_replay [--replay-mode] [--translations PATH] [--device-type TYPE] [--branch NAME] [--min-car-mono-ns NS]\n\n\
                         Reads raw Cap'n Proto Event messages from stdin and writes one JSON line per stepped carState tick to stdout."
                    );
                    return Ok(None);
                }
                "--replay-mode" => cli.replay_mode = true,
                "--translations" => {
                    let path = args
                        .next()
                        .ok_or_else(|| "missing value for --translations".to_owned())?;
                    cli.translations = Some(PathBuf::from(path));
                }
                "--device-type" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "missing value for --device-type".to_owned())?;
                    cli.device_type = Some(value);
                }
                "--branch" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "missing value for --branch".to_owned())?;
                    cli.branch = Some(value);
                }
                "--min-car-mono-ns" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "missing value for --min-car-mono-ns".to_owned())?;
                    cli.min_car_mono_ns = value
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --min-car-mono-ns: {value}"))?;
                }
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        Ok(Some(cli))
    }

    fn translations_dir(&self) -> PathBuf {
        if let Some(path) = &self.translations {
            return path.clone();
        }
        let root = env::var_os("OPENPILOT_ROOT").map_or_else(
            || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."),
            PathBuf::from,
        );
        root.join("openpilot/selfdrive/ui/translations")
    }
}

#[derive(Default)]
struct ReplayEffects {
    params: BTreeMap<String, Vec<u8>>,
    now_ns: u64,
    replay_mode: bool,
    seen_road_camera: bool,
    seen_wide_camera: bool,
}

impl ReplayEffects {
    fn raw(&self, key: &str) -> Option<&[u8]> {
        self.params
            .get(key)
            .map(Vec::as_slice)
            .filter(|value| !value.is_empty())
    }
}

impl AlertParams for ReplayEffects {
    fn text(&mut self, key: &str) -> Result<Option<String>, callbacks::Error> {
        let Some(bytes) = self.raw(key) else {
            return Ok(None);
        };
        Ok(std::str::from_utf8(bytes).ok().map(str::to_owned))
    }

    fn integer(&mut self, key: &str) -> Result<i32, callbacks::Error> {
        let bytes = self.raw(key).unwrap_or(&[]);
        openpilot_beepd::integer(bytes).map_err(|source| callbacks::Error::IntegerParameter {
            key: key.to_owned(),
            source,
        })
    }

    fn boolean(&mut self, key: &str) -> Result<bool, callbacks::Error> {
        Ok(self.raw(key) == Some(&b"1"[..]))
    }
}

impl CarSpecificParams for ReplayEffects {
    type Error = callbacks::Error;

    fn get_bool(&mut self, key: &str) -> Result<bool, Self::Error> {
        self.boolean(key)
    }

    fn put_bool(&mut self, key: &str, value: bool) -> Result<(), Self::Error> {
        self.params.insert(
            key.to_owned(),
            if value { b"1".to_vec() } else { b"0".to_vec() },
        );
        Ok(())
    }
}

impl Effects for ReplayEffects {
    fn presence(&mut self, key: &str) -> Result<bool, Error> {
        match key {
            "NNFFModelName" => Ok(self.text(key)?.is_some()),
            "Offroad_ExcessiveActuation" => {
                let Some(bytes) = self.raw(key) else {
                    return Ok(false);
                };
                let json = param_conversion::json_text(bytes)
                    .and_then(|text| JsonValue::parse(&text).ok());
                Ok(matches!(json, Some(value) if !matches!(value.view(), JsonView::Null)))
            }
            _ => Ok(self.raw(key).is_some()),
        }
    }

    fn wide_camera(&mut self) -> Result<bool, Error> {
        Ok(match self.raw("UseWideCamera") {
            Some(bytes) => bytes == b"1",
            None => {
                openpilot_params::metadata("UseWideCamera").and_then(|info| info.default)
                    == Some("1")
            }
        })
    }

    fn personality(&mut self) -> Result<Personality, Error> {
        let Some(bytes) = self.raw("LongitudinalPersonality") else {
            return Ok(Personality::standard());
        };
        Ok(match param_conversion::decimal(bytes) {
            Some(value) => Personality(value),
            None => Personality::standard(),
        })
    }

    fn remove(&mut self, key: &str) -> Result<(), Error> {
        self.params.remove(key);
        Ok(())
    }

    fn offroad(&mut self, _key: &str, _extra: Option<&str>) -> Result<(), Error> {
        Ok(())
    }

    fn event(&mut self, _name: &str, _fields: Fields) -> Result<(), Error> {
        Ok(())
    }

    fn monotonic(&mut self) -> f64 {
        self.now_ns as f64 * 1e-9
    }

    fn timestamp(&mut self) -> Result<u64, Error> {
        Ok(self.now_ns)
    }

    fn available_streams(&mut self) -> Result<Vec<VisionStream>, Error> {
        if self.replay_mode {
            return Ok(Vec::new());
        }
        let mut streams = Vec::new();
        if self.seen_road_camera {
            streams.push(VisionStream::Road);
        }
        if self.seen_wide_camera {
            streams.push(VisionStream::WideRoad);
        }
        Ok(streams)
    }
}

#[derive(Default)]
struct ReplayPublications {
    selfdrive_state: Option<Vec<u8>>,
    onroad_events_published: bool,
}

impl ReplayPublications {
    fn clear(&mut self) {
        self.selfdrive_state = None;
        self.onroad_events_published = false;
    }
}

impl Publications for ReplayPublications {
    fn send(&mut self, topic: &str, bytes: &[u8]) -> Result<(), Error> {
        match topic {
            "selfdriveState" => self.selfdrive_state = Some(bytes.to_vec()),
            "onroadEvents" => self.onroad_events_published = true,
            _ => {}
        }
        Ok(())
    }
}

struct Runner {
    controller: Controller,
    state: State,
    catalog: Catalog,
    subscribed: HashSet<String>,
    pending: BTreeMap<String, Vec<u8>>,
    min_event_mono_ns: u64,
    last_step_ns: u64,
}

#[derive(Serialize)]
struct OutputFrame {
    mono_ns: u64,
    frame: i64,
    state: &'static str,
    enabled: bool,
    active: bool,
    alert_type: String,
    alert_status: &'static str,
    alert_size: &'static str,
    alert_text1: String,
    alert_text2: String,
    events: Vec<String>,
    event_ids: Vec<u16>,
    engageable: bool,
    experimental_mode: bool,
    onroad_events_published: bool,
}

fn device_type_name(kind: DeviceType) -> &'static str {
    match kind {
        DeviceType::Unknown => "unknown",
        DeviceType::Neo => "neo",
        DeviceType::ChffrAndroid => "chffrAndroid",
        DeviceType::ChffrIos => "chffrIos",
        DeviceType::Tici => "tici",
        DeviceType::Pc => "pc",
        DeviceType::Tizi => "tizi",
        DeviceType::Mici => "mici",
    }
}

fn openpilot_state_name(state: OpenpilotState) -> &'static str {
    match state {
        OpenpilotState::Disabled => "disabled",
        OpenpilotState::PreEnabled => "preEnabled",
        OpenpilotState::Enabled => "enabled",
        OpenpilotState::SoftDisabling => "softDisabling",
        OpenpilotState::Overriding => "overriding",
    }
}

fn alert_status_name(status: AlertStatus) -> &'static str {
    match status {
        AlertStatus::Normal => "normal",
        AlertStatus::UserPrompt => "userPrompt",
        AlertStatus::Critical => "critical",
    }
}

fn alert_size_name(size: AlertSize) -> &'static str {
    match size {
        AlertSize::None => "none",
        AlertSize::Small => "small",
        AlertSize::Mid => "mid",
        AlertSize::Full => "full",
    }
}

fn read_capnp_frame(reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut first = [0u8; 4];
    let mut filled = 0;
    while filled < 4 {
        match reader.read(&mut first[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated capnp segment count",
                ));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    let seg_count_minus_1 = u32::from_le_bytes(first);
    let seg_count = (seg_count_minus_1 as usize)
        .checked_add(1)
        .filter(|&count| count <= 512)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid capnp segment count")
        })?;
    let pad = usize::from(seg_count % 2 == 0) * 4;
    let header_rest = seg_count * 4 + pad;
    let mut header = vec![0u8; header_rest];
    reader.read_exact(&mut header)?;
    let mut total_words: u64 = 0;
    for chunk in header[..seg_count * 4].chunks_exact(4) {
        let words = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        total_words = total_words
            .checked_add(u64::from(words))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "capnp word overflow"))?;
    }
    let body_bytes = usize::try_from(
        total_words
            .checked_mul(8)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "capnp byte overflow"))?,
    )
    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "capnp message too large"))?;
    if body_bytes > 512 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "capnp message exceeds 512 MiB limit",
        ));
    }
    let mut raw = Vec::with_capacity(4 + header_rest + body_bytes);
    raw.extend_from_slice(&first);
    raw.extend_from_slice(&header);
    let start = raw.len();
    raw.resize(start + body_bytes, 0);
    reader.read_exact(&mut raw[start..])?;
    Ok(Some(raw))
}

fn matching_topic<'a>(
    event: event::Reader<'_>,
    subscribed: &'a HashSet<String>,
) -> Option<&'a str> {
    let dynamic_value::Reader::Struct(dynamic) = event.into() else {
        return None;
    };
    let field = dynamic.which().ok()??;
    let name = field.get_proto().get_name().ok()?.to_str().ok()?;
    subscribed.get(name).map(String::as_str)
}

fn build_output_frame(
    mono_ns: u64,
    frame: i64,
    controller: &Controller,
    catalog: &Catalog,
    publications: &ReplayPublications,
) -> Result<OutputFrame, Box<dyn std::error::Error>> {
    let ss_bytes = publications
        .selfdrive_state
        .as_deref()
        .ok_or("selfdriveState not published on step")?;
    let ss_msg = serialize::read_message(
        Cursor::new(ss_bytes),
        ReaderOptions {
            traversal_limit_in_words: None,
            nesting_limit: 64,
        },
    )?;
    let ss_ev = ss_msg.get_root::<event::Reader<'_>>()?;
    let event::Which::SelfdriveState(ss) = ss_ev.which()? else {
        return Err("published selfdriveState had unexpected union variant".into());
    };
    let ss = ss?;
    let snapshot = controller.snapshot();
    let event_ids = snapshot.events;
    let mut events: Vec<String> = event_ids
        .iter()
        .map(|&id| {
            EventName::try_from(id)
                .ok()
                .and_then(|name| catalog.get(name))
                .map(|def| def.name.clone())
                .unwrap_or_else(|| format!("unknown_{id}"))
        })
        .collect();
    events.sort();
    Ok(OutputFrame {
        mono_ns,
        frame,
        state: openpilot_state_name(ss.get_state()?),
        enabled: ss.get_enabled(),
        active: ss.get_active(),
        alert_type: ss.get_alert_type()?.to_str()?.to_owned(),
        alert_status: alert_status_name(ss.get_alert_status()?),
        alert_size: alert_size_name(ss.get_alert_size()?),
        alert_text1: ss.get_alert_text1()?.to_str()?.to_owned(),
        alert_text2: ss.get_alert_text2()?.to_str()?.to_owned(),
        events,
        event_ids,
        engageable: ss.get_engageable(),
        experimental_mode: ss.get_experimental_mode(),
        onroad_events_published: publications.onroad_events_published,
    })
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let reader_options = ReaderOptions {
        traversal_limit_in_words: None,
        nesting_limit: 64,
    };
    let translations_dir = cli.translations_dir();
    let mut input = BufReader::with_capacity(256 * 1024, io::stdin().lock());
    let mut out = BufWriter::with_capacity(256 * 1024, io::stdout().lock());

    let mut effects = ReplayEffects {
        replay_mode: cli.replay_mode,
        ..ReplayEffects::default()
    };
    let mut publications = ReplayPublications::default();
    let mut init_device_type: Option<String> = None;
    let mut init_branch: Option<String> = None;
    let mut init_seen = false;
    let mut runner: Option<Runner> = None;

    while let Some(raw) = read_capnp_frame(&mut input)? {
        let msg = serialize::read_message(Cursor::new(&raw), reader_options)?;
        let ev = msg.get_root::<event::Reader<'_>>()?;
        let mono_ns = ev.get_log_mono_time();

        match ev.which() {
            Ok(event::Which::InitData(init)) => {
                if runner.is_none() && !init_seen {
                    let init = init?;
                    init_device_type = Some(device_type_name(init.get_device_type()?).to_owned());
                    init_branch = Some(init.get_git_branch()?.to_str()?.to_owned());
                    for entry in init.get_params()?.get_entries()?.iter() {
                        let key = entry.get_key()?.to_str()?;
                        let value = entry.get_value()?;
                        effects.params.insert(key.to_owned(), value.to_vec());
                    }
                    init_seen = true;
                }
            }
            Ok(event::Which::CarParams(cp)) => {
                if runner.is_none() {
                    let config = Config::read(cp?)?;
                    let device_type = cli
                        .device_type
                        .clone()
                        .or_else(|| init_device_type.clone())
                        .unwrap_or_else(|| "tici".to_owned());
                    let branch = cli
                        .branch
                        .clone()
                        .or_else(|| init_branch.clone())
                        .unwrap_or_default();
                    let language_setting = effects.text("LanguageSetting")?;
                    let language =
                        Multilang::new(&translations_dir, language_setting.as_deref())?;
                    let is_mici = device_type == "mici";
                    let mode = Mode {
                        replay: cli.replay_mode,
                        simulation: false,
                        testing_closet: false,
                        device_type,
                        nvme_present: false,
                        branch,
                    };
                    effects.now_ns = mono_ns;
                    let mut controller = Controller::new(config, (mode, language), &mut effects)?;
                    controller.params_cycle(&mut effects)?;
                    let (sub_names, sub_options) = controller.subscription();
                    let sub_names_owned: Vec<String> =
                        sub_names.into_iter().map(str::to_owned).collect();
                    let sub_name_refs: Vec<&str> =
                        sub_names_owned.iter().map(String::as_str).collect();
                    let state = State::new(&sub_name_refs, sub_options)?;
                    let subscribed: HashSet<String> = sub_names_owned.into_iter().collect();
                    let catalog = Catalog::load(is_mici)?;
                    runner = Some(Runner {
                        controller,
                        state,
                        catalog,
                        subscribed,
                        pending: BTreeMap::new(),
                        min_event_mono_ns: mono_ns.max(cli.min_car_mono_ns),
                        last_step_ns: 0,
                    });
                }
            }
            Ok(event::Which::CarState(_)) => {
                if let Some(runner) = &mut runner {
                    if mono_ns < runner.min_event_mono_ns {
                        continue;
                    }
                    let step_ns = if runner.last_step_ns == 0 || mono_ns > runner.last_step_ns {
                        mono_ns
                    } else {
                        runner.last_step_ns.saturating_add(1)
                    };
                    runner.last_step_ns = step_ns;
                    let now_s = step_ns as f64 * 1e-9;
                    effects.now_ns = step_ns;
                    let batch: Vec<Vec<u8>> = std::mem::take(&mut runner.pending)
                        .into_values()
                        .collect();
                    runner.state.update(now_s, &batch)?;
                    let car = CarFrame::from_event(&raw)?;
                    publications.clear();
                    runner.controller.step(
                        (&car, &mut runner.state, false),
                        &mut effects,
                        &mut publications,
                    )?;
                    let output = build_output_frame(
                        mono_ns,
                        runner.state.frame(),
                        &runner.controller,
                        &runner.catalog,
                        &publications,
                    )?;
                    serde_json::to_writer(&mut out, &output)?;
                    out.write_all(b"\n")?;
                }
            }
            _ => {
                if let Some(runner) = &mut runner {
                    if mono_ns >= runner.min_event_mono_ns {
                        if let Some(topic) = matching_topic(ev, &runner.subscribed) {
                            let topic_owned = topic.to_owned();
                            if topic_owned == "roadCameraState" {
                                effects.seen_road_camera = true;
                            } else if topic_owned == "wideRoadCameraState" {
                                effects.seen_wide_camera = true;
                            }
                            runner.pending.insert(topic_owned, raw);
                        }
                    }
                }
            }
        }
    }

    out.flush()?;
    Ok(())
}

fn main() -> ExitCode {
    let cli = match Cli::parse() {
        Ok(Some(cli)) => cli,
        Ok(None) => return ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ssikssik_selfdrived_replay: {error}");
            return ExitCode::FAILURE;
        }
    };
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ssikssik_selfdrived_replay: {error}");
            ExitCode::FAILURE
        }
    }
}
