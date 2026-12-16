//! Offline EV4 CAN -> liveTracks audit. Pass the standalone rust/bin directory
//! and consecutive rlog.zst files from one drive, beginning with CarParams.
//! Only recorded batch metadata determines inputs. Outputs pair in publication
//! order, never by searching for matching objects or the closest timestamp.
//! Optional --first-processing-delay-ns N before rust/bin injects one startup
//! delay for a separate fault-recovery experiment. --first-processing-timeout
//! is shorthand for the first nanosecond past the limit. Optional
//! --startup-clock-ns N sets the initial monotonic clock at engine entry so
//! initial stale carState backlog frames drop as StaleEgoState. Never infer
//! timing from recorded outputs or change the comparison criteria.
use capnp::{
    message::{Builder, ReaderOptions},
    serialize,
};
use openpilot_can::Packet;
use openpilot_cereal::{
    car_capnp::{car_params, radar_data},
    log_capnp::event,
};
use openpilot_radarcan::{
    batch::{Ego, Reason as BatchReason, MAX_AGE_NS},
    data::Data,
    databases::Databases,
    decoder::{hyundai::Environment, Config, Interface},
    numerics::Numerics,
    runtime::{Engine, Io, Reason},
    settings::Settings,
    wire, Error,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    env,
    fs::File,
    io::Read,
    path::PathBuf,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct Profile(BTreeMap<String, i32>);
impl Settings for Profile {
    fn integer(&mut self, key: &'static str) -> std::result::Result<i32, Error> {
        self.0
            .get(key)
            .copied()
            .ok_or(Error::Contract("missing recorded radar setting"))
    }
}

struct Offline {
    db: Databases,
    math: Numerics,
    profile: Profile,
    now: u64,
    first_delay_ns: Option<u64>,
    expect_timeout: bool,
    timeout_seen: bool,
    allow_startup_stale: bool,
    actual: VecDeque<Vec<u8>>,
}
impl Io for Offline {
    fn monotonic_ns(&mut self) -> u64 {
        self.now
    }
    fn create_interface(&mut self, config: &Config) -> std::result::Result<Interface, Error> {
        Interface::with_settings(
            config.clone(),
            &mut Environment {
                databases: &mut self.db,
                clock: &mut || self.now,
                emit: &mut |_: &str| {},
                settings: &mut self.profile,
            },
        )
    }
    fn track_flip(&mut self) -> std::result::Result<bool, Error> {
        match self.profile.integer("RadarTrackFlip")? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Contract("invalid flip flag")),
        }
    }
    fn update(
        &mut self,
        state: &mut Interface,
        ego: Ego,
        packets: &[Packet],
    ) -> std::result::Result<Option<Data>, Error> {
        let result = state.update_carrot(
            ego.v_ego,
            ego.a_ego,
            ego.receive_ns as f64 * 1e-9,
            packets,
            &mut self.math,
            &mut |_| {},
        )?;
        if let Some(delay) = self.first_delay_ns.take() {
            self.now = self.now.checked_add(delay).ok_or(Error::IntegerOverflow)?;
        }
        Ok(result)
    }
    fn publish(&mut self, data: Data, valid: bool) -> std::result::Result<(), Error> {
        let bytes = wire::encode(&data, valid, self.now)
            .map_err(|_| Error::Contract("failed to serialize liveTracks"))?;
        self.actual.push_back(bytes);
        Ok(())
    }
    fn input_error(&mut self, reason: Reason) -> std::result::Result<(), Error> {
        if self.expect_timeout && !self.timeout_seen && reason == Reason::ProcessingTimeout {
            self.timeout_seen = true;
            return Ok(());
        }
        if self.allow_startup_stale && reason == Reason::Batch(BatchReason::StaleEgoState) {
            return Ok(());
        }
        Err(Error::Contract("incomplete CAN batch or timeout"))
    }
}

#[derive(Default, Serialize)]
struct Audit {
    #[serde(skip_serializing_if = "Option::is_none")]
    first_processing_delay_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    startup_clock_ns: Option<u64>,
    injected_startup_timeout: bool,
    batches: usize,
    packets: usize,
    frames: usize,
    invalid: usize,
    points: usize,
    corner235: usize,
    different: usize,
    first_difference: BTreeMap<&'static str, usize>,
    max_abs_difference: BTreeMap<&'static str, f64>,
    nonfinite_difference: BTreeMap<&'static str, usize>,
    by_source: BTreeMap<String, usize>,
    differences: BTreeMap<&'static str, usize>,
    unpaired_recorded: usize,
    unpaired_replayed: usize,
}

fn same(a: f32, b: f32) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}
impl Audit {
    fn check(&mut self, field: &'static str, ok: bool) {
        if !ok {
            self.first_difference.entry(field).or_insert(self.frames);
            *self.differences.entry(field).or_default() += 1;
        }
    }
    fn compare(&mut self, recorded: &[u8], replayed: &[u8]) -> Result<()> {
        let old = self.differences.values().sum::<usize>();
        let ra = serialize::read_message(recorded, ReaderOptions::new())?;
        let rb = serialize::read_message(replayed, ReaderOptions::new())?;
        let a = ra.get_root::<event::Reader>()?;
        let b = rb.get_root::<event::Reader>()?;
        self.frames += 1;
        self.invalid += usize::from(!a.get_valid());
        self.check("valid", a.get_valid() == b.get_valid());
        let (event::LiveTracks(x), event::LiveTracks(y)) = (a.which()?, b.which()?) else {
            return Err("expected liveTracks".into());
        };
        let (x, y) = (x?, y?);
        self.check(
            "flip",
            x.get_radar_track_flipped() == y.get_radar_track_flipped(),
        );
        self.check(
            "display",
            x.get_has_display_data() == y.get_has_display_data(),
        );
        let (u, v) = (x.get_errors()?, y.get_errors()?);
        self.check(
            "errors",
            u.get_can_error() == v.get_can_error()
                && u.get_radar_fault() == v.get_radar_fault()
                && u.get_wrong_config() == v.get_wrong_config()
                && u.get_radar_unavailable_temporary() == v.get_radar_unavailable_temporary(),
        );
        for (left, right) in [
            (x.get_points()?, y.get_points()?),
            (x.get_display_points()?, y.get_display_points()?),
        ] {
            self.check("point_count", left.len() == right.len());
            for (p, q) in left.iter().zip(right.iter()) {
                self.points += 1;
                self.corner235 += usize::from(
                    p.get_radar_source()? == radar_data::radar_point::RadarSource::Corner235,
                );
                self.check("id", p.get_track_id() == q.get_track_id());
                self.check("source", p.get_radar_source()? == q.get_radar_source()?);
                self.check("state", p.get_track_state() == q.get_track_state());
                self.check("measured", p.get_measured() == q.get_measured());
                for (field, a, b) in [
                    ("dRel", p.get_d_rel(), q.get_d_rel()),
                    ("yRel", p.get_y_rel(), q.get_y_rel()),
                    ("vRel", p.get_v_rel(), q.get_v_rel()),
                    ("aRel", p.get_a_rel(), q.get_a_rel()),
                    ("yvRel", p.get_yv_rel(), q.get_yv_rel()),
                    ("vLead", p.get_v_lead(), q.get_v_lead()),
                    ("aLead", p.get_a_lead(), q.get_a_lead()),
                    ("jLead", p.get_j_lead(), q.get_j_lead()),
                ] {
                    if !same(a, b) {
                        self.check(field, false);
                        let key = format!("{:?}/{field}", p.get_radar_source()?);
                        *self.by_source.entry(key).or_default() += 1;
                        if a.is_finite() && b.is_finite() {
                            let delta = (f64::from(a) - f64::from(b)).abs();
                            let max = self.max_abs_difference.entry(field).or_default();
                            *max = max.max(delta);
                        } else {
                            *self.nonfinite_difference.entry(field).or_default() += 1;
                        }
                    }
                }
            }
        }
        self.different += usize::from(old != self.differences.values().sum::<usize>());
        Ok(())
    }
}

fn first_delay(
    args: &mut std::iter::Peekable<impl Iterator<Item = std::ffi::OsString>>,
) -> Result<Option<u64>> {
    if args
        .next_if(|s| s == "--first-processing-timeout")
        .is_some()
    {
        return Ok(Some(MAX_AGE_NS + 1));
    }
    if args
        .next_if(|s| s == "--first-processing-delay-ns")
        .is_some()
    {
        let value = args.next().ok_or("missing first processing delay in ns")?;
        return Ok(Some(
            value
                .to_str()
                .ok_or("invalid first processing delay")?
                .parse()?,
        ));
    }
    Ok(None)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    first_delay_ns: Option<u64>,
    startup_clock_ns: Option<u64>,
}

fn parse_options(
    args: &mut std::iter::Peekable<impl Iterator<Item = std::ffi::OsString>>,
) -> Result<Options> {
    let mut options = Options::default();
    loop {
        if let Some(delay) = first_delay(args)? {
            if options.first_delay_ns.replace(delay).is_some() {
                return Err("duplicate first processing delay".into());
            }
        } else if args.next_if(|s| s == "--startup-clock-ns").is_some() {
            let value = args.next().ok_or("missing startup clock in ns")?;
            let parsed = value.to_str().ok_or("invalid startup clock")?.parse()?;
            if options.startup_clock_ns.replace(parsed).is_some() {
                return Err("duplicate startup clock".into());
            }
        } else {
            break;
        }
    }
    Ok(options)
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1).peekable();
    let options = parse_options(&mut args)?;
    let first_delay_ns = options.first_delay_ns;
    let startup_clock_ns = options.startup_clock_ns;
    let bin = PathBuf::from(args.next().ok_or("missing rust/bin")?);
    let mut io = Offline {
        db: Databases::new(bin.join("radarcan-dbc")),
        math: Numerics::load(&bin.join("radarcan-numerics"))?,
        profile: Profile::default(),
        now: 0,
        first_delay_ns,
        expect_timeout: first_delay_ns.is_some_and(|ns| ns > MAX_AGE_NS),
        timeout_seen: false,
        allow_startup_stale: false,
        actual: VecDeque::new(),
    };
    let mut config: Option<Config> = None;
    let mut engine = None;
    let mut batches = VecDeque::new();
    let mut can = VecDeque::new();
    let mut refs = VecDeque::new();
    let mut audit = Audit {
        first_processing_delay_ns: first_delay_ns,
        startup_clock_ns,
        ..Audit::default()
    };
    let (mut last_state, mut last_track, mut last_can) = (0, 0, 0);
    for path in args {
        let mut buf = Vec::new();
        const MAX: u64 = 512 * 1024 * 1024;
        zstd::Decoder::new(File::open(path)?)?
            .take(MAX + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX {
            return Err("oversize segment".into());
        }
        let mut rest = &buf[..];
        while !rest.is_empty() {
            let before = rest;
            let msg = serialize::read_message_from_flat_slice(&mut rest, ReaderOptions::new())?;
            let e = msg.get_root::<event::Reader>()?;
            let raw = &before[..before.len() - rest.len()];
            let stamp = e.get_log_mono_time();
            match e.which() {
                Ok(event::InitData(init)) => {
                    for entry in init?.get_params()?.get_entries()?.iter() {
                        let key = entry.get_key()?.to_str()?;
                        if matches!(
                            key,
                            "EnableRadarTracks"
                                | "EnableCornerRadar"
                                | "RadarTrackFlip"
                                | "HyundaiCameraSCC"
                        ) {
                            let v = std::str::from_utf8(entry.get_value()?)?.parse()?;
                            if io
                                .profile
                                .0
                                .insert(key.to_owned(), v)
                                .is_some_and(|last| last != v)
                            {
                                return Err("radar settings changed within drive".into());
                            }
                        }
                    }
                }
                Ok(event::CarParams(cp)) => {
                    let mut m = Builder::new_default();
                    m.set_root::<car_params::Owned>(cp?)?;
                    let c = wire::config(&serialize::write_message_to_words(&m))?;
                    if c.candidate != "KIA_EV4" {
                        return Err("not an EV4 drive".into());
                    }
                    if let Some(prev) = &config {
                        if prev.brand != c.brand
                            || prev.delay != c.delay
                            || prev.period != c.period
                            || prev.unavailable != c.unavailable
                            || prev.flags != c.flags
                            || prev.ext_flags != c.ext_flags
                            || prev.safety_count != c.safety_count
                        {
                            return Err("radar configuration changed within drive".into());
                        }
                    } else {
                        config = Some(c);
                    }
                }
                Ok(event::Can(_)) => {
                    advance(&mut last_can, stamp)?;
                    can.push_back(wire::can(raw)?);
                }
                Ok(event::CarState(_)) => {
                    let ego = wire::ego(raw)?;
                    advance(&mut last_state, ego.receive_ns)?;
                    batches.push_back(ego);
                }
                Ok(event::LiveTracks(_)) => {
                    advance(&mut last_track, stamp)?;
                    refs.push_back(raw.to_vec());
                }
                _ => {}
            }
        }
        if engine.is_none() {
            let first_receive = batches.front().ok_or("no first ego state")?.receive_ns;
            io.now = startup_clock_ns.unwrap_or(first_receive);
            engine = Some(Engine::new(
                config.clone().ok_or("first segment needs carParams")?,
                &mut io,
                first_delay_ns.is_none() && startup_clock_ns.is_none(),
            )?);
        }
        let state = engine.as_mut().unwrap();
        while let Some(ego) = batches.front().copied() {
            if ego.last_can_ns > last_can {
                break;
            }
            while can.front().is_some_and(|p| p.mono_time <= ego.last_can_ns) {
                state.batches.add_can(can.pop_front());
            }
            let startup_backlog = audit.batches == 0
                && startup_clock_ns.is_some_and(|start| {
                    ego.receive_ns < start && start - ego.receive_ns > MAX_AGE_NS
                });
            io.allow_startup_stale = startup_backlog;
            io.now = io.now.max(ego.receive_ns);
            state.add_state(ego);
            let metrics = state.process(&mut io)?;
            io.allow_startup_stale = false;
            if startup_backlog && metrics.processed_batches == 0 && metrics.pending_states == 0 {
                batches.pop_front();
                while !refs.is_empty() && !io.actual.is_empty() {
                    audit.compare(&refs.pop_front().unwrap(), &io.actual.pop_front().unwrap())?;
                }
                continue;
            }
            if audit.batches == 0 && io.expect_timeout != io.timeout_seen {
                return Err("unexpected startup processing timeout result".into());
            }
            if metrics.processed_batches != 1 || metrics.pending_states != 0 {
                return Err("unmatched CAN input".into());
            }
            audit.batches += 1;
            audit.packets += ego.packet_count as usize;
            batches.pop_front();
            while !refs.is_empty() && !io.actual.is_empty() {
                audit.compare(&refs.pop_front().unwrap(), &io.actual.pop_front().unwrap())?;
            }
        }
        if refs.len() > 4096 || io.actual.len() > 4096 {
            return Err("excess unpaired scans".into());
        }
    }
    audit.injected_startup_timeout = io.timeout_seen;
    audit.unpaired_recorded = refs.len();
    audit.unpaired_replayed = io.actual.len();
    println!("{}", serde_json::to_string(&audit)?);
    if !batches.is_empty()
        || audit.frames == audit.invalid
        || audit.points == 0
        || audit.different > 0
        || !refs.is_empty()
        || !io.actual.is_empty()
    {
        return Err("incomplete or different radar replay".into());
    }
    Ok(())
}
fn advance(last: &mut u64, stamp: u64) -> Result<()> {
    if stamp <= *last {
        return Err("missing, duplicate or reversed timestamp".into());
    }
    *last = stamp;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_radarcan::point::{Point, Source};

    #[test]
    fn startup_delay_is_explicit_and_preserves_the_binary_path() {
        for (options, expected) in [
            (vec![], None),
            (vec!["--first-processing-timeout"], Some(MAX_AGE_NS + 1)),
            (
                vec!["--first-processing-delay-ns", "100000000"],
                Some(MAX_AGE_NS),
            ),
        ] {
            let mut args = options
                .into_iter()
                .chain(["rust/bin"])
                .map(Into::into)
                .peekable();
            assert_eq!(first_delay(&mut args).unwrap(), expected);
            assert_eq!(args.next().unwrap(), "rust/bin");
        }
        for arg in ["-1", "1.5", "18446744073709551616"] {
            let mut args = ["--first-processing-delay-ns", arg]
                .into_iter()
                .map(Into::into)
                .peekable();
            assert!(first_delay(&mut args).is_err());
        }
    }

    #[test]
    fn startup_clock_option_parses_and_preserves_binary_path() {
        for (options, expected) in [
            (vec![], Options::default()),
            (
                vec!["--startup-clock-ns", "500000000"],
                Options {
                    first_delay_ns: None,
                    startup_clock_ns: Some(500_000_000),
                },
            ),
            (
                vec![
                    "--startup-clock-ns",
                    "500000000",
                    "--first-processing-timeout",
                ],
                Options {
                    first_delay_ns: Some(MAX_AGE_NS + 1),
                    startup_clock_ns: Some(500_000_000),
                },
            ),
            (
                vec![
                    "--first-processing-delay-ns",
                    "42",
                    "--startup-clock-ns",
                    "900000000",
                ],
                Options {
                    first_delay_ns: Some(42),
                    startup_clock_ns: Some(900_000_000),
                },
            ),
        ] {
            let mut args = options
                .into_iter()
                .chain(["rust/bin"])
                .map(Into::into)
                .peekable();
            assert_eq!(parse_options(&mut args).unwrap(), expected);
            assert_eq!(args.next().unwrap(), "rust/bin");
        }
        for invalid in [
            vec!["--startup-clock-ns"],
            vec!["--startup-clock-ns", "-1"],
            vec!["--startup-clock-ns", "18446744073709551616"],
            vec!["--startup-clock-ns", "1", "--startup-clock-ns", "2"],
        ] {
            let mut args = invalid.into_iter().map(Into::into).peekable();
            assert!(parse_options(&mut args).is_err());
        }
    }

    #[test]
    fn time_must_increase_even_across_files() {
        let mut last = 0;
        assert!(advance(&mut last, 0).is_err());
        advance(&mut last, 10).unwrap();
        assert!(advance(&mut last, 10).is_err());
        assert!(advance(&mut last, 9).is_err());
        assert_eq!(last, 10);
        advance(&mut last, 11).unwrap();
    }

    #[test]
    fn compare_identity_kinematics_and_validity_independently() {
        let mut audit = Audit::default();
        let mut data = Data::default();
        data.points.push(Point {
            radar_source: Source::Corner235,
            track_id: 42,
            a_rel: f32::NAN,
            ..Default::default()
        });
        let reference = wire::encode(&data, true, 100).unwrap();
        audit
            .compare(&reference, &wire::encode(&data, true, 99).unwrap())
            .unwrap();
        assert_eq!(audit.different, 0);
        data.points[0].track_id += 1;
        data.points[0].a_rel = 0.;
        audit
            .compare(&reference, &wire::encode(&data, false, 99).unwrap())
            .unwrap();
        assert_eq!(audit.different, 1);
        assert_eq!(audit.corner235, 2);
        assert_eq!(audit.nonfinite_difference["aRel"], 1);
        assert_eq!(audit.first_difference["valid"], 2);
        assert_eq!(
            audit.differences,
            BTreeMap::from([("id", 1), ("aRel", 1), ("valid", 1)])
        );
        data.points.clear();
        audit
            .compare(&reference, &wire::encode(&data, true, 99).unwrap())
            .unwrap();
        assert_eq!(audit.differences["point_count"], 1);
    }
}
