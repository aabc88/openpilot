//! File-only EV4 replay. No sockets, hardware, transmitters or production parameter store.
//! Use one ordered sequence of trusted zstd rlog segments per invocation. Report differences from historical
//! decisions separately from violations of the bounds on the recomputed output.
//! --recorded-control only substitutes the input to Hyundai::apply, so we can
//! distinguish controller differences from timing and vehicle interface effects.
use capnp::{dynamic_value, message::ReaderOptions, serialize};
use openpilot_can::{Frame, Packet};
use openpilot_card::brands::hyundai::{flags, ApplyInput, Hyundai, Setup};
use openpilot_cereal::{car_capnp::car_control, log_capnp::event};
use openpilot_control_policy::numerics::Numerics;
use openpilot_controlsd::{
    config::Config, controller::Controls, input_decode, interface::ControlInterface, publication,
    SERVICES,
};
use openpilot_messaging::state::{Options, Poll, State};
use openpilot_params::Params;
use std::{error::Error, fs::File, io::Read, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn angle(data: &[u8]) -> Result<(i16, u8, u8)> {
    if data.len() != 24 {
        return Err("unexpected LFA_ALT length".into());
    }
    let signed = (i16::from_le_bytes([data[4], data[5]]) << 2) >> 2;
    Ok((signed, (data[3] >> 4) & 3, data[6]))
}

// Hyundai SCC_CONTROL fields from the bundled CAN-FD DBC, in 0.01 m/s².
fn acceleration(data: &[u8]) -> Result<(u16, u16)> {
    if data.len() != 32 {
        return Err("unexpected SCC_CONTROL length".into());
    }
    Ok((
        (u16::from_le_bytes([data[17], data[18]]) >> 4) & 0x7ff,
        u16::from_le_bytes([data[16], data[17]]) & 0x7ff,
    ))
}

#[derive(Default, serde::Serialize)]
struct Stats {
    recorded_control: bool,
    steps: usize,
    driver_pressed: usize,
    releases: usize,
    lat_active: usize,
    long_active: usize,
    lateral_decision_diff: usize,
    rust_only_active: usize,
    lateral_diff_after_warmup: usize,
    rust_only_long: usize,
    longitudinal_decision_diff: usize,
    frames: usize,
    steering: usize,
    missing: usize,
    compared: usize,
    angle_diff: usize,
    active_diff: usize,
    active_diff_matches_logged_decision: usize,
    angle_delta_over_one_degree: usize,
    accel_delta_over_half: usize,
    torque_diff: usize,
    max_angle_delta_tenths: u16,
    accel_frames: usize,
    accel_compared: usize,
    accel_raw_diff: usize,
    accel_value_diff: usize,
    max_accel_delta_hundredths: u16,
    max_tenths: u16,
    max_accel_diff: f32,
    violations: usize,
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let recorded_control = args.first().is_some_and(|a| a == "--recorded-control");
    let [root, first, rest @ ..] = &args[usize::from(recorded_control)..] else {
        return Err("expected standalone package root and rlog.zst".into());
    };
    let root = Path::new(root);
    let tmp = tempfile::tempdir()?;
    let mut p = Params::open(tmp.path(), "d")?;
    for (name, value) in [
        ("HyundaiCameraSCC", "1"),
        ("EV4ShudderDamping", "1"),
        ("IsMetric", "1"),
        ("ControlsReady", "1"),
        ("FingerPrints", "{0:{},1:{},2:{},3:{},4:{},5:{},6:{},7:{}}"),
    ] {
        p.put(name, value.as_bytes())?;
    }

    let mut stats = Stats {
        recorded_control,
        ..Stats::default()
    };
    // SubMaster delivers at most one update per topic per poll.
    let mut batch = std::collections::BTreeMap::new();
    let mut can = vec![];
    let mut pending = None;
    let mut pending_accel = None;
    let mut active = false;

    let mut chain = None;
    let mut events = vec![];
    let mut last = None;
    let mut prior_end = None;
    for (index, segment) in std::iter::once(first).chain(rest).enumerate() {
        let mut data = vec![];
        zstd::Decoder::new(File::open(segment)?)?
            .take(256 << 20)
            .read_to_end(&mut data)?;
        if data.len() == 256 << 20 {
            return Err("oversized segment".into());
        }
        let mut stream = data.as_slice();

        let mut params = vec![];
        let mut settings = std::collections::BTreeMap::new();
        while !stream.is_empty() {
            let start = stream;
            let msg = serialize::read_message_from_flat_slice(&mut stream, ReaderOptions::new())?;
            let ev = msg.get_root::<event::Reader>()?;
            let dynamic_value::Reader::Struct(d) = ev.into() else {
                unreachable!()
            };
            let Some(field) = d.which()? else { continue };
            let name = field.get_proto().get_name()?.to_str()?;
            if let event::InitData(init) = ev.which()? {
                // Only controller scalars. Never copy the device parameter directory.
                for entry in init?.get_params()?.get_entries()?.iter() {
                    let key = entry.get_key()?.to_str()?;
                    if matches!(
                        key,
                        "AlwaysLateral"
                            | "CustomSR"
                            | "SteerRatioRate"
                            | "EV4ShudderDamping"
                            | "SteerActuatorDelay"
                            | "LatSmoothSec"
                            | "LanelessCentering"
                            | "LatSuspendAngleDeg"
                            | "UseLaneLineCurveSpeed"
                            | "LongTuningKf"
                            | "LongTuningKpV"
                            | "LongTuningKiV"
                            | "CenterToFrontRatio"
                            | "StoppingAccel"
                            | "IsMetric"
                            | "HyundaiCameraSCC"
                            | "AutoTurnControlSpeedTurn"
                            | "JetlinkLaneChangeBoost"
                            | "PocketLaneHold"
                            | "AutoCruiseControl"
                            | "StopGoAssist"
                            | "StopGoStartStrength"
                    ) {
                        let value = entry.get_value()?;
                        if !std::str::from_utf8(value)?.parse::<f64>()?.is_finite() {
                            return Err("invalid setting".into());
                        }
                        settings.insert(key.to_owned(), value.to_vec());
                    }
                }
            } else if name == "carParams" {
                if let event::CarParams(cp) = ev.which()? {
                    let mut builder = capnp::message::Builder::new_default();
                    builder.set_root(cp?)?;
                    params = serialize::write_message_to_words(&builder);
                }
            } else if SERVICES.contains(&name) || matches!(name, "can" | "carControl" | "sendcan") {
                events.push((
                    ev.get_log_mono_time(),
                    name,
                    start[..start.len() - stream.len()].to_vec(),
                ));
            }
        }
        events.sort_by_key(|e| e.0);
        if let Some(end) = prior_end {
            if !events
                .iter()
                .any(|(ns, _, _)| *ns > end && *ns - end <= 1_000_000_000)
            {
                return Err("missing or out-of-order segment".into());
            }
        }
        let config = Config::decode(&params)?;
        if config.fingerprint != "KIA_EV4" || !config.angle || config.flags & flags::CAMERA_SCC == 0
        {
            return Err("expected camera SCC angle-control EV4".into());
        }

        if let Some(t) = last {
            let start = events.first().ok_or("empty segment")?.0;
            if start < t || start - t > 1_000_000_000 {
                return Err("non-contiguous segments".into());
            }
        }
        let end = events.last().ok_or("empty segment")?.0;
        prior_end = Some(end);
        // Logs interleave publishers across segment boundaries. Retain a tail to
        // sort with the next segment without buffering a whole drive.
        let split = if index == rest.len() {
            events.len()
        } else {
            events.partition_point(|x| x.0 < end.saturating_sub(500_000_000))
        };
        let current = events.drain(..split);
        for (key, value) in settings {
            p.put(&key, &value)?;
        }
        if chain.is_none() {
            let interface = ControlInterface::new(
                &config,
                &mut p,
                &root.join("opendbc/car/torque_data"),
                Numerics::load(&root.join("rust/bin/controlsd-numerics"))?,
            )?;
            let controls = Controls::new(config, interface, &mut p)?;
            let vehicle = Hyundai::new(Setup {
                params_bytes: &params,
                settings: Params::open(tmp.path(), "d")?,
                dbc_root: &root.join("rust/bin/radarcan-dbc"),
                fingerprints: &[],
                now_ns: current.as_slice().first().ok_or("empty segment")?.0,
            })?;
            let state = State::new(
                &SERVICES,
                Options {
                    poll: Poll::One("selfdriveState".into()),
                    ..Options::default()
                },
            )?;

            chain = Some((controls, vehicle, state));
        }
        let (controls, vehicle, state) = chain.as_mut().unwrap();
        for (ns, name, packet_bytes) in current {
            last = Some(ns);
            let mut bytes = packet_bytes.as_slice();
            if SERVICES.contains(&name) {
                batch.insert(name, packet_bytes);
                continue;
            }
            let msg = serialize::read_message_from_flat_slice(&mut bytes, ReaderOptions::new())?;
            match msg.get_root::<event::Reader>()?.which()? {
                event::Can(list) => {
                    let mut frames = vec![];
                    for f in list?.iter() {
                        frames.push(Frame {
                            address: f.get_address(),
                            bus: f.get_src(),
                            data: f.get_dat()?.to_vec(),
                        });
                    }
                    can.push(Packet {
                        mono_time: ns,
                        frames,
                    });
                }
                event::CarControl(original) => {
                    let now = ns as f64 * 1e-9;
                    state.update(now, &batch.values().map(|b| b.to_vec()).collect::<Vec<_>>())?;
                    batch.clear();
                    vehicle.update(&can, ns)?;
                    can.clear();
                    if ![
                        "carState",
                        "modelV2",
                        "longitudinalPlan",
                        "lateralPlan",
                        "selfdriveState",
                        "liveParameters",
                    ]
                    .iter()
                    .all(|k| state.topic(k).is_ok_and(|t| t.seen))
                    {
                        continue;
                    }
                    let event::CarState(cs) = state.topic("carState")?.event()?.which()? else {
                        unreachable!()
                    };
                    let event::ModelV2(model) = state.topic("modelV2")?.event()?.which()? else {
                        unreachable!()
                    };
                    let event::RadarState(radar) = state.topic("radarState")?.event()?.which()?
                    else {
                        unreachable!()
                    };
                    let cs = cs?;
                    vehicle.commit_state(cs)?;
                    let input = input_decode::decode(state, now)?;
                    let command = controls.control(&input, &mut p)?;
                    if !command.errors.is_empty() {
                        return Err("control error".into());
                    }
                    let published =
                        publication::publish(controls, &input, &command, &mut p, || ns)?;
                    let packet = serialize::read_message(&published[1][..], ReaderOptions::new())?;
                    let event::CarControl(cc) = packet.get_root::<event::Reader>()?.which()? else {
                        unreachable!()
                    };
                    let cc = cc?;
                    let reference = original?;
                    let applied = if recorded_control { reference } else { cc };
                    let output = vehicle.apply(ApplyInput {
                        control: applied,
                        now_ns: ns,
                        monotonic_ns: ns,
                        model: Some(model?),
                        radar: Some(radar?),
                        subscribers: None,
                        initialized: true,
                        lateral_ready: true,
                        impact_reboot: false,
                        vision: None,
                    })?;
                    vehicle.take_logs();
                    let act = output
                        .actuators
                        .get_root_as_reader::<car_control::actuators::Reader>()?;
                    stats.steps += 1;
                    if cc.get_lat_active() && !reference.get_lat_active() {
                        stats.rust_only_active += 1;
                    }
                    stats.lateral_diff_after_warmup += usize::from(
                        stats.steps > 300 && cc.get_lat_active() != reference.get_lat_active(),
                    );
                    stats.rust_only_long +=
                        usize::from(cc.get_long_active() && !reference.get_long_active());
                    stats.driver_pressed += usize::from(cs.get_steering_pressed());
                    stats.releases += usize::from(active && !cc.get_lat_active());
                    active = cc.get_lat_active();
                    stats.lat_active += usize::from(active);
                    stats.long_active += usize::from(cc.get_long_active());
                    stats.lateral_decision_diff +=
                        usize::from(active != reference.get_lat_active());
                    stats.longitudinal_decision_diff +=
                        usize::from(cc.get_long_active() != reference.get_long_active());
                    stats.max_accel_diff = stats
                        .max_accel_diff
                        .max((act.get_accel() - reference.get_actuators()?.get_accel()).abs());
                    stats.frames += output.can.len();
                    let degrees = act.get_steering_angle_deg();
                    if !degrees.is_finite() || degrees.abs() > 175. || !act.get_accel().is_finite()
                    {
                        stats.violations += 1;
                    }
                    if let Some(f) = output.can.iter().find(|f| f.bus == 0 && f.address == 0x1a0) {
                        stats.accel_frames += 1;
                        pending_accel = Some((ns, acceleration(&f.data)?));
                    }
                    if pending.take().is_some() {
                        stats.missing += 1;
                    }
                    if let Some(f) = output.can.iter().find(|f| f.bus == 0 && f.address == 0xcb) {
                        let (raw, mode, torque) = angle(&f.data)?;
                        stats.steering += 1;
                        stats.max_tenths = stats.max_tenths.max(raw.unsigned_abs());
                        if raw.unsigned_abs() > 1750
                            || (!applied.get_lat_active() && (mode == 2 || torque != 0))
                            || (mode == 2 && (f32::from(raw) * 0.1 - degrees).abs() > 0.051)
                        {
                            stats.violations += 1;
                        }
                        pending = Some((ns, raw, mode, torque, reference.get_lat_active()));
                    }
                }
                event::Sendcan(list) => {
                    let frames = list?;
                    if let Some((time, (raw, value))) = pending_accel {
                        if ns - time > 30_000_000 {
                            pending_accel = None;
                        } else if let Some(f) = frames
                            .iter()
                            .find(|f| f.get_address() == 0x1a0 && f.get_src() == 0)
                        {
                            let (r, v) = acceleration(f.get_dat()?)?;
                            stats.accel_compared += 1;
                            stats.accel_delta_over_half += usize::from(v.abs_diff(value) > 50);
                            stats.accel_raw_diff += usize::from(r != raw);
                            stats.accel_value_diff += usize::from(v != value);
                            stats.max_accel_delta_hundredths =
                                stats.max_accel_delta_hundredths.max(v.abs_diff(value));
                            pending_accel = None;
                        }
                    }
                    if let Some((time, raw, mode, torque, reference_active)) = pending.take() {
                        if let Some(frame) = frames.iter().find(|f| {
                            f.get_address() == 0xcb && f.get_src() == 0 && ns - time <= 20_000_000
                        }) {
                            let (r, m, t) = angle(frame.get_dat()?)?;
                            stats.compared += 1;
                            stats.max_angle_delta_tenths =
                                stats.max_angle_delta_tenths.max(raw.abs_diff(r));
                            stats.angle_diff += usize::from(raw != r);
                            stats.active_diff += usize::from(mode != m);
                            stats.active_diff_matches_logged_decision +=
                                usize::from(mode != m && (mode == 2) == reference_active);
                            stats.angle_delta_over_one_degree += usize::from(raw.abs_diff(r) > 10);
                            stats.torque_diff += usize::from(torque != t);
                        } else {
                            stats.missing += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    stats.missing += usize::from(pending.is_some());
    println!("{}", serde_json::to_string(&stats)?);
    if stats.lateral_decision_diff != 0 || stats.longitudinal_decision_diff != 0 {
        return Err("activation decisions differ".into());
    }
    if stats.violations != 0
        || stats.compared == 0
        || stats.steps == 0
        || stats.steering != stats.steps
        || stats.accel_compared == 0
    {
        return Err("invalid output or no comparable steering data".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_short_frames_and_decode_signed_angles_and_both_accelerations() {
        assert!(angle(&[0; 23]).is_err());
        assert!(acceleration(&[0; 31]).is_err());
        let mut lfa = [0; 24];
        lfa[3..7].copy_from_slice(&[0x20, 0x2a, 0x39, 90]);
        assert_eq!(angle(&lfa).unwrap(), (-1750, 2, 90));
        let mut scc = [0; 32];
        scc[16..19].copy_from_slice(&[0xff, 0x03, 0x40]);
        assert_eq!(acceleration(&scc).unwrap(), (1024, 1023));
    }
}
