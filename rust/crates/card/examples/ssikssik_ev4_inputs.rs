//! File-only companion to rust.tools.ssikssik_ev4_inputs. Read one drive per
//! process. No controller, sockets, diagnostic requests or production Params.
use openpilot_card::brands::hyundai::{
    cluster_fields::front_lead,
    config::CarConfig,
    lead::{scc_fields, Lead, LeadLateralFilter},
    wire::Values,
};
use openpilot_params::Params;
use serde::Deserialize;
use std::io::{self, BufRead, Write};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Input {
    CarParams(Vec<u8>),
    Radar([Lead; 2]),
    Path([Vec<f64>; 2]),
    Tick(u64, Option<([f64; 3], bool)>),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    // Empty, isolated storage. CarConfig::decode reads HyundaiCameraSCC for
    // bus selection only. We consume only the safety-profile decision.
    let settings = Params::open(temp.path(), "d")?;
    let mut filter = LeadLateralFilter::default();
    let mut radar = None;
    let mut path = None;
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut configured = false;
    let mut previous = None;
    for line in io::stdin().lock().lines() {
        match serde_json::from_str::<Input>(&line?)? {
            Input::CarParams(bytes) => {
                let config = CarConfig::decode(&bytes, &settings)?;
                if config.candidate != "KIA_EV4" {
                    return Err("expected KIA_EV4".into());
                }
                configured = true;
                writeln!(output, "{}", config.kick)?;
                output.flush()?;
            }
            Input::Radar(leads) => radar = Some(leads),
            Input::Path(xy) => path = Some(xy),
            Input::Tick(ns, stock) => {
                if !configured || previous.is_some_and(|last| ns <= last) {
                    return Err("missing profile or non-increasing carOutput time".into());
                }
                previous = Some(ns);
                let leads = radar.as_ref().ok_or("missing radar")?;
                let [x, y] = path.as_ref().ok_or("missing path")?;
                let lateral = filter.update(leads, (x, y))?;
                let fields = scc_fields(leads, (x, y), Some(lateral))?;
                let mut result = fields.to_vec();
                if let Some(([detect, distance, offset], enabled)) = stock {
                    let mut data = Values::from([
                        ("FF_DETECT".into(), detect),
                        ("FF_DISTANCE".into(), distance),
                        ("FF_LATERAL".into(), offset),
                    ]);
                    front_lead(&mut data, (leads, (x, y), enabled, Some(lateral)))?;
                    result.extend([data["FF_DETECT"], data["FF_DISTANCE"], data["FF_LATERAL"]]);
                }
                serde_json::to_writer(&mut output, &(ns, lateral, result))?;
                writeln!(output)?;
                output.flush()?;
            }
        }
    }
    if previous.is_none() {
        return Err("no paired carOutput samples".into());
    }
    Ok(())
}
