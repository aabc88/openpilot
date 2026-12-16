use crate::{reports::Position, Error};
use num_traits::ToPrimitive;
use openpilot_cereal::log_capnp::gps_location_data::{self, SensorSource};
use std::f64::consts::PI;
fn float(value: f64) -> f32 {
    value as f32
}
pub fn timestamp(week: u16, millis: u32) -> Result<i64, Error> {
    let seconds = 0.001 * f64::from(millis) - 18.;
    let whole = seconds
        .trunc()
        .to_i64()
        .ok_or(Error::Protocol("GPS seconds"))?;
    let micros = (seconds.fract() * 1e6)
        .round_ties_even()
        .to_i64()
        .ok_or(Error::Protocol("GPS microseconds"))?;
    let total = ((315_964_800 + i64::from(week) * 604_800 + whole) * 1_000_000) + micros;
    let seconds = total
        .div_euclid(1_000_000)
        .to_f64()
        .ok_or(Error::Protocol("GPS epoch"))?
        + total
            .rem_euclid(1_000_000)
            .to_f64()
            .ok_or(Error::Protocol("GPS fractional epoch"))?
            / 1e6;
    (seconds * 1e3)
        .to_i64()
        .ok_or(Error::Protocol("GPS timestamp"))
}
pub fn fill(mut target: gps_location_data::Builder<'_>, data: &Position) -> Result<bool, Error> {
    let velocity = [
        data.q_flt_vel_enu_mps[1],
        data.q_flt_vel_enu_mps[0],
        -data.q_flt_vel_enu_mps[2],
    ];
    let sigma = [
        data.q_flt_vel_sigma_mps[1],
        data.q_flt_vel_sigma_mps[0],
        -data.q_flt_vel_sigma_mps[2],
    ];
    target.set_latitude(data.t_dbl_final_pos_lat_lon[0] * 180. / PI);
    target.set_longitude(data.t_dbl_final_pos_lat_lon[1] * 180. / PI);
    target.set_altitude(f64::from(data.q_flt_final_pos_alt));
    target.set_speed(float(
        velocity
            .iter()
            .map(|value| f64::from(*value).powi(2))
            .sum::<f64>()
            .sqrt(),
    ));
    target.set_bearing_deg(float(f64::from(data.q_flt_heading_rad) * 180. / PI));
    target.set_unix_timestamp_millis(timestamp(data.w_gps_week_number, data.q_gps_fix_time_ms)?);
    target.set_source(SensorSource::Qcomdiag);
    target.set_v_n_e_d(&velocity)?;
    target.set_vertical_accuracy(data.q_flt_vdop);
    target.set_bearing_accuracy_deg(if data.q_flt_heading_unc_rad != 0. {
        float(f64::from(data.q_flt_heading_unc_rad) * 180. / PI)
    } else {
        180.
    });
    target.set_speed_accuracy(float(
        sigma
            .iter()
            .map(|value| f64::from(*value).powi(2))
            .sum::<f64>()
            .sqrt(),
    ));
    let has_fix = data.q_flt_vdop != 500.;
    target.set_has_fix(has_fix);
    Ok(has_fix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;

    #[test]
    fn loss_and_reacquisition_publish_current_fix_and_time() -> Result<(), Error> {
        let mut data = Position::decode(&[0; Position::SIZE])?;
        data.w_gps_week_number = 2200;
        for (ms, vdop, fix) in [
            (18_000, 1., true),
            (19_000, 500., false),
            (20_000, 2., true),
        ] {
            data.q_gps_fix_time_ms = ms;
            data.q_flt_vdop = vdop;
            let mut builder = Builder::new_default();
            assert_eq!(fill(builder.init_root(), &data)?, fix);
            let gps = builder.get_root_as_reader::<gps_location_data::Reader<'_>>()?;
            assert_eq!(gps.get_has_fix(), fix);
            assert_eq!(
                gps.get_unix_timestamp_millis(),
                1_646_524_800_000 + i64::from(ms) - 18_000
            );
        }
        assert_eq!(timestamp(2200, 604_799_999)? + 1, timestamp(2201, 0)?);
        Ok(())
    }

    #[test]
    fn fill_narrows_f64_overflow_without_failing() -> Result<(), Error> {
        let mut data = Position::decode(&[0; Position::SIZE])?;
        data.w_gps_week_number = 2200;
        data.q_gps_fix_time_ms = 18_000;
        data.q_flt_vdop = 1.0;
        data.q_flt_heading_rad = 1e38_f32;
        data.q_flt_heading_unc_rad = 1e38_f32;
        data.q_flt_vel_enu_mps = [f32::MAX, f32::MAX, 0.0];
        data.q_flt_vel_sigma_mps = [f32::MAX, f32::MAX, 0.0];

        let mut builder = Builder::new_default();
        assert!(fill(builder.init_root(), &data)?);
        let gps = builder.get_root_as_reader::<gps_location_data::Reader<'_>>()?;
        assert!(gps.get_bearing_deg().is_infinite() && gps.get_bearing_deg().is_sign_positive());
        assert!(
            gps.get_bearing_accuracy_deg().is_infinite()
                && gps.get_bearing_accuracy_deg().is_sign_positive()
        );
        assert!(gps.get_speed().is_infinite() && gps.get_speed().is_sign_positive());
        assert!(
            gps.get_speed_accuracy().is_infinite() && gps.get_speed_accuracy().is_sign_positive()
        );

        data.q_flt_heading_rad = -1e38_f32;
        data.q_flt_heading_unc_rad = 0.0;
        data.q_flt_vel_enu_mps = [3.0, 4.0, 0.0];
        data.q_flt_vel_sigma_mps = [0.0, 0.0, 0.0];
        let mut builder = Builder::new_default();
        assert!(fill(builder.init_root(), &data)?);
        let gps = builder.get_root_as_reader::<gps_location_data::Reader<'_>>()?;
        assert!(gps.get_bearing_deg().is_infinite() && gps.get_bearing_deg().is_sign_negative());
        assert_eq!(gps.get_bearing_accuracy_deg(), 180.0);
        assert!((gps.get_speed() - 5.0).abs() < 1e-6);
        Ok(())
    }
}
