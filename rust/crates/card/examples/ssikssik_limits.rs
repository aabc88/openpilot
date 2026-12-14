//! Replay numeric reference rows only. This executable never starts card or opens CAN.
use openpilot_card::brands::hyundai::{
    limits::{acceleration_command, actuator_values, angle_limit, jerk_limits, AngleInput},
    shudder::{Damper, Smoother},
};
use std::io::{self, BufRead, Read};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = io::stdin().lock();
    let mut row = [0u8; 20 * 8];
    let mut smoother = Smoother::default();
    let mut damper = Damper::default();
    let mut last = 0.;
    let (mut rows, mut active, mut segments) = (0_u64, 0_u64, 0_u64);
    let mut mismatches = [0_u64; 7];
    let mut max_error = [0_f64; 7];
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut row)?;
        let mut fields = [0_f64; 20];
        for (field, bytes) in fields.iter_mut().zip(row.chunks_exact(8)) {
            *field = f64::from_le_bytes(bytes.try_into()?);
        }
        if !fields.iter().all(|v| v.is_finite())
            || fields[7] <= 0.
            || fields[8] <= 0.
            || ![0, 4, 5]
                .iter()
                .all(|&n| fields[n] == 0. || fields[n] == 1.)
        {
            return Err("invalid reference fields".into());
        }
        if fields[0] == 1. {
            smoother = Smoother::default();
            damper = Damper::default();
            last = 0.;
            segments += 1;
        }
        if segments == 0 {
            return Err("first row requires a segment boundary".into());
        }
        let on = fields[4] == 1.;
        let desired = smoother.update(fields[1], fields[2], on)?;
        last = angle_limit(AngleInput {
            desired,
            previous: last,
            speed: fields[2],
            measured: fields[3],
            active: on,
            wheelbase: fields[7],
            ratio: fields[8],
            max_angle: 175.,
            y_std: Some(fields[9]),
            ev4: true,
        })?;
        let cap = damper.update(fields[6], fields[2], on && fields[5] == 0.)?;
        let [upper, lower] = jerk_limits(fields[10], fields[11], fields[12])?;
        if last.abs() > 175. || !(0.0..=250.).contains(&cap) {
            return Err("limit exceeded".into());
        }
        let [angle, accel] = actuator_values(last, acceleration_command(fields[10]))?;
        for (i, out) in [
            desired,
            last,
            cap,
            upper,
            lower,
            f64::from(angle),
            f64::from(accel),
        ]
        .iter()
        .enumerate()
        {
            let diff = (out - fields[13 + i]).abs();
            if !diff.is_finite() {
                return Err("non-finite output".into());
            }
            if diff > 1e-8 {
                mismatches[i] += 1;
            }
            max_error[i] = max_error[i].max(diff);
        }
        rows += 1;
        active += u64::from(on);
    }
    println!(
        "{}",
        serde_json::json!({"rows":rows,"lat_active":active,"segments":segments,
        "fields":["filtered","angle","cap","jerk_upper","jerk_lower","output_angle","output_accel"],"mismatches":mismatches,"max_error":max_error})
    );
    if rows == 0 || mismatches != [0; 7] {
        return Err("reference mismatch or empty input".into());
    }
    Ok(())
}
