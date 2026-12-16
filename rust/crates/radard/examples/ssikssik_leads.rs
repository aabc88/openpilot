//! Offline radard replay. Supply EnableRadarTracks, EnableCornerRadar and
//! consecutive rlog.zst segments from one drive, starting with carParams.
//! The car and model anchors must match exactly. radarState does not stamp
//! liveTracks or livePose, so select the latest samples at the later anchor.
//! With --publication (after optional --trace), use the latest tracks and pose
//! as of radarState publication on the same set of eligible rows.
//! Differences are diagnostic, not a claim about the original receive order.
//! Prefix the arguments with --trace to stream the actual input timestamps
//! and selections to rust.tools.ssikssik_radar_compare instead of a summary.
use capnp::{
    message::{Builder, ReaderOptions},
    serialize,
};
use openpilot_cereal::{
    car_capnp::car_params,
    log_capnp::{event, radar_state::lead_data},
};
use openpilot_messaging::state::State;
use openpilot_radard::{
    daemon::{self, Radar, SERVICES},
    wire,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::{self, Read, Write},
};

#[derive(Default, Serialize)]
struct Comparison {
    recorded: usize,
    replayed: usize,
    presence_diff: usize,
    identity_diff: usize,
    distance_diff: usize,
    speed_diff: usize,
    first_diff_frame: Option<usize>,
}

impl Comparison {
    fn observe(&mut self, frame: usize, a: lead_data::Reader<'_>, b: lead_data::Reader<'_>) {
        self.recorded += usize::from(a.get_status());
        self.replayed += usize::from(b.get_status());
        if a.get_status() != b.get_status() {
            self.presence_diff += 1;
        } else if !a.get_status() {
            return;
        } else {
            let id =
                (a.get_radar(), a.get_radar_track_id()) != (b.get_radar(), b.get_radar_track_id());
            let distance = !close(a.get_d_rel(), b.get_d_rel());
            let speed = !close(a.get_v_rel(), b.get_v_rel());
            self.identity_diff += usize::from(id);
            self.distance_diff += usize::from(distance);
            self.speed_diff += usize::from(speed);
            if !id && !distance && !speed {
                return;
            }
        }
        self.first_diff_frame.get_or_insert(frame);
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.001
}

#[derive(Default, Serialize)]
struct Summary {
    frames: usize,
    missing_input: usize,
    invalid_reference: usize,
    primary: Comparison,
    secondary: Comparison,
    left: Comparison,
    right: Comparison,
    cut_in: Comparison,
    closing_merge_diff: usize,
}

type Samples = BTreeMap<u64, Vec<u8>>;
fn latest(samples: &Samples, cutoff: u64) -> Option<&Vec<u8>> {
    samples.range(..=cutoff).next_back().map(|(_, v)| v)
}

fn select_inputs(
    history: &[Samples; 4],
    model: u64,
    car: u64,
    stamp: u64,
    publication: bool,
) -> Result<Option<[Vec<u8>; 4]>, &'static str> {
    let anchor = car.max(model);
    if anchor > stamp {
        return Err("radarState input anchor is later than publication");
    }
    // Never fill a hole in the baseline using a later sample. Otherwise the
    // two detector histories would advance by a different number of frames.
    let (Some(m), Some(c), Some(t), Some(p)) = (
        history[0].get(&model),
        history[1].get(&car),
        latest(&history[2], anchor),
        latest(&history[3], anchor),
    ) else {
        return Ok(None);
    };
    let (t, p) = if publication {
        (
            latest(&history[2], stamp).unwrap_or(t),
            latest(&history[3], stamp).unwrap_or(p),
        )
    } else {
        (t, p)
    };
    Ok(Some([m.clone(), c.clone(), t.clone(), p.clone()]))
}

fn signature(lead: lead_data::Reader<'_>) -> (bool, bool, i32, f32, f32) {
    (
        lead.get_status(),
        lead.get_radar(),
        lead.get_radar_track_id(),
        lead.get_d_rel(),
        lead.get_v_rel(),
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1).peekable();
    let trace = args.next_if(|s| s == "--trace").is_some();
    let publication = args.next_if(|s| s == "--publication").is_some();
    let mut writer = io::BufWriter::new(io::stdout().lock());
    let mode = args.next().ok_or("missing radar mode")?.parse::<i32>()?;
    let corner = args.next().ok_or("missing corner mode")?.parse::<i32>()?;
    let mut radar = None;
    let mut counts = Summary::default();
    let mut state = State::new(&SERVICES, daemon::options())?;
    let mut history: [Samples; 4] = Default::default();
    for file in args {
        let mut bytes = Vec::new();
        zstd::Decoder::new(File::open(file)?)?
            .take(512 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 512 * 1024 * 1024 {
            return Err("oversize segment".into());
        }
        let mut rest = &bytes[..];
        let mut references = BTreeMap::new();
        while !rest.is_empty() {
            let before = rest;
            let msg = serialize::read_message_from_flat_slice(&mut rest, ReaderOptions::new())?;
            let e = msg.get_root::<event::Reader>()?;
            let raw = &before[..before.len() - rest.len()];
            let slot = match e.which() {
                Ok(event::CarParams(value)) if radar.is_none() => {
                    let mut cp = Builder::new_default();
                    cp.set_root::<car_params::Owned>(value?)?;
                    radar = Some(Radar::new(wire::configuration(
                        &serialize::write_message_to_words(&cp),
                        mode,
                        corner,
                    )?));
                    continue;
                }
                Ok(event::ModelV2(_)) => 0,
                Ok(event::CarState(_)) => 1,
                Ok(event::LiveTracks(_)) => 2,
                Ok(event::LivePose(_)) => 3,
                Ok(event::RadarState(_)) => {
                    references.insert(e.get_log_mono_time(), raw);
                    continue;
                }
                _ => continue,
            };
            history[slot].insert(e.get_log_mono_time(), raw.to_vec());
        }
        let radar = radar.as_mut().ok_or("start replay with carParams")?;
        for (stamp, raw) in references {
            let msg = serialize::read_message(raw, ReaderOptions::new())?;
            let e = msg.get_root::<event::Reader>()?;
            let event::RadarState(expected) = e.which()? else {
                unreachable!()
            };
            let a = expected?;
            let car = a.get_car_state_mono_time();
            let model = a.get_md_mono_time();
            let Some(inputs) = select_inputs(&history, model, car, stamp, publication)? else {
                counts.missing_input += 1;
                continue;
            };
            state.update(stamp as f64 * 1e-9, &inputs)?;
            let result = radar
                .process(&state, stamp)?
                .ok_or("no radar publication")?;
            let message = serialize::read_message(&result[..], ReaderOptions::new())?;
            let event::RadarState(out) = message.get_root::<event::Reader>()?.which()? else {
                return Err("unexpected output".into());
            };
            let b = out?;
            if trace {
                let inputs = [
                    stamp,
                    b.get_md_mono_time(),
                    b.get_car_state_mono_time(),
                    state.topic("liveTracks")?.log_mono_time,
                    state.topic("livePose")?.log_mono_time,
                ];
                let leads = [
                    b.get_lead_one()?,
                    b.get_lead_two()?,
                    b.get_lead_left()?,
                    b.get_lead_right()?,
                    b.get_lead_cut_in_risk()?,
                ]
                .map(signature);
                serde_json::to_writer(&mut writer, &(inputs, e.get_valid(), leads))?;
                writeln!(writer)?;
            }
            if !e.get_valid() {
                counts.invalid_reference += 1;
                continue;
            }
            counts.frames += 1;
            counts
                .primary
                .observe(counts.frames, a.get_lead_one()?, b.get_lead_one()?);
            counts
                .secondary
                .observe(counts.frames, a.get_lead_two()?, b.get_lead_two()?);
            counts
                .left
                .observe(counts.frames, a.get_lead_left()?, b.get_lead_left()?);
            counts
                .right
                .observe(counts.frames, a.get_lead_right()?, b.get_lead_right()?);
            counts.cut_in.observe(
                counts.frames,
                a.get_lead_cut_in_risk()?,
                b.get_lead_cut_in_risk()?,
            );
            counts.closing_merge_diff +=
                usize::from(a.get_closing_merge() != b.get_closing_merge());
        }
        for samples in &mut history {
            if let Some((&last, _)) = samples.last_key_value() {
                *samples = samples.split_off(&last.saturating_sub(1_000_000_000));
            }
        }
    }
    if !trace {
        writeln!(writer, "{}", serde_json::to_string(&counts)?)?;
    }
    writer.flush()?;
    if counts.frames == 0 {
        return Err("no aligned valid radar frames".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(times: &[u8]) -> Samples {
        times.iter().map(|&t| (u64::from(t), vec![t])).collect()
    }

    #[test]
    fn publication_only_advances_tracks_and_pose_up_to_stamp() {
        let history = [
            samples(&[1, 3]),
            samples(&[2, 3]),
            samples(&[1, 3, 5]),
            samples(&[2, 4, 5]),
        ];
        for (publication, expected) in [(false, [1, 2, 1, 2]), (true, [1, 2, 3, 4])] {
            let row = select_inputs(&history, 1, 2, 4, publication)
                .unwrap()
                .unwrap();
            assert_eq!(row.map(|v| v[0]), expected);
        }
    }

    #[test]
    fn both_modes_reject_future_anchors_and_skip_missing_baseline_samples() {
        for publication in [false, true] {
            for i in 0..4 {
                let mut history: [Samples; 4] = std::array::from_fn(|_| samples(&[1, 3]));
                history[i].remove(&1);
                assert!(select_inputs(&history, 1, 1, 3, publication)
                    .unwrap()
                    .is_none());
                assert!(select_inputs(&history, 1, 3, 2, publication).is_err());
                assert!(select_inputs(&history, 3, 1, 2, publication).is_err());
            }
        }
    }
}
