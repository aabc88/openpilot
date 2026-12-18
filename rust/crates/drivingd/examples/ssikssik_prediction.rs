//! Offline JSON-lines oracle. No device, Params, publishers or socket.
use openpilot_driving_modeld::{runtime::Decoder, ssikssik, usb_model::Controls};
use openpilot_modeld::{
    action::{from_plan, Action, ActionInputs, PlanActionInput},
    inputs::PolicyInputs,
};
use serde::Deserialize;
use std::io::{self, BufRead};

#[derive(Deserialize)]
struct Frame {
    values: Vec<f32>,
    inputs: ActionInputs,
    live_delay: f64,
    desire: i32,
    right: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let id = std::env::args().nth(1).ok_or("missing model")?;
    let meta = ssikssik::metadata(&id)?;
    let mut decoder = Decoder::new(meta)?;
    let mut previous = Action::default();
    let mut inputs = PolicyInputs::new(512)?;
    let recurrent = meta.input_shapes.contains_key("state_img_q");
    let [start, end] = meta.output_slices["hidden_state"];
    for line in io::stdin().lock().lines() {
        let frame: Frame = serde_json::from_str(&line?)?;
        let controls = Controls {
            desire: frame.desire,
            is_rhd: frame.right,
            lateral_time: frame.inputs.lat_action_t,
            longitudinal_time: frame.inputs.long_action_t,
            speed: frame.inputs.v_ego,
        };
        decoder
            .internal_controls(controls, frame.live_delay)
            .apply(&mut inputs);
        let p = decoder.decode(&frame.values)?;
        let action = from_plan(
            PlanActionInput {
                plan: &p.plan,
                direct_action: p.direct_action,
                direct_curvature: p.direct_curvature,
            },
            previous,
            frame.inputs,
        );
        let heads: &[&[f32]] = &[
            p.plan.as_flattened(),
            p.plan_std.as_flattened(),
            &p.pose.mean,
            &p.pose.std,
            &p.wide_euler.mean,
            &p.wide_euler.std,
            &p.road_transform.mean,
            &p.road_transform.std,
            &p.lanes.mean,
            &p.lanes.std,
            &p.edges.mean,
            &p.edges.std,
            &p.leads.mean,
            &p.leads.std,
            &p.lane_prob,
            &p.lead_prob,
            &p.meta,
            &p.desire_state,
            &p.desire_prediction,
        ];
        println!(
            "{}",
            serde_json::json!({
                "heads": heads, "action": action,
                "packed": &inputs.packed()[..if recurrent {12} else {524}]
            })
        );
        if !recurrent {
            inputs.set_features(&frame.values[start..end])?;
        }
        previous = Action {
            desired_curvature: f64::from(action.desired_curvature as f32),
            desired_acceleration: f64::from(action.desired_acceleration as f32),
            desired_velocity: f64::from(action.desired_velocity as f32),
            should_stop: action.should_stop,
            ..Action::default()
        };
    }
    Ok(())
}
