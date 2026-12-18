//! Compare the two stock-curve predicates with records from ssikssik_observations.py.
use openpilot_ssikssik_man::serv::{CarState, CarrotServ};
use std::io::{self, BufRead, Read};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = io::stdin().lock();
    let mut frame = [0u8; 22];
    let mut car = CarState::default();
    let (mut rows, mut available, mut enabled, mut ramp, mut mismatches) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut frame)?;
        car.vehicle_navi_curve_speed = f64::from_le_bytes(frame[0..8].try_into()?);
        car.vehicle_navi_curve_curvature = f64::from_le_bytes(frame[8..16].try_into()?);
        if !car.vehicle_navi_curve_speed.is_finite()
            || !car.vehicle_navi_curve_curvature.is_finite()
            || [16, 17, 19, 20, 21].iter().any(|&n| frame[n] > 1)
        {
            return Err("invalid curve sample".into());
        }
        car.vehicle_navi_curve_road_allowed = frame[16] != 0;
        car.vehicle_navi_curve_route_active = frame[17] != 0;
        car.vehicle_navi_curve_route_state = frame[18];
        car.vehicle_navi_curve_is_ramp = frame[19] != 0;
        let a = CarrotServ::vehicle_curve_available(&car);
        let e = CarrotServ::curve_allowed(&car, false, true, true, true);
        available += u64::from(a);
        enabled += u64::from(e);
        ramp += u64::from(e && car.vehicle_navi_curve_is_ramp);
        rows += 1;
        mismatches += u64::from(a != (frame[20] != 0) || e != (frame[21] != 0));
    }
    println!(
        "{}",
        serde_json::json!({"curve_rows":rows,"available":available,"enabled":enabled,"enabled_ramp":ramp,"mismatches":mismatches})
    );
    if rows == 0 || mismatches != 0 {
        return Err("curve reference empty or mismatched".into());
    }
    Ok(())
}
