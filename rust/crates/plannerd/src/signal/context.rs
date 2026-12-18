//! Required current calibration, camera identity and angular-motion context.
use super::transport::Service;
#[derive(Debug, serde::Deserialize)]
pub struct Context {
    pub calibration: Service,
    pub camera: Service,
    pub device: Service,
    pub pose: Service,
    pub calibrated: bool,
    pub device_type: String,
    pub sensor: String,
    pub rpy: Vec<f64>,
    pub pose_timestamp_ns: u64,
    pub inputs_ok: bool,
    pub posenet_ok: bool,
    pub sensors_ok: bool,
    pub angular_valid: bool,
    pub orientation_valid: bool,
    pub angular: Vec<f64>,
    pub angular_std: Vec<f64>,
}
#[derive(Debug, serde::Serialize)]
pub struct GeometryContext {
    pub focal: f64,
    pub rpy: [f64; 3],
    pub turning: bool,
    pub yaw_deg_s: Option<f64>,
    pub rate_uncertain: bool,
}
/// Focal length (px) of the 1344x760 signal view: the OS04C10 road camera
/// natively; the 1928x1208 AR0231/OX03C10 camera (focal 2648) after
/// signal-observer scales it by 1344/1928 and keeps the middle rows.
pub fn focal(sensor: &str) -> Option<f64> {
    match sensor {
        "os04c10" => Some(1141.5),
        "ar0231" | "ox03c10" => Some(2648. * 1344. / 1928.),
        _ => None,
    }
}
impl Context {
    pub fn geometry(&self, now: f64) -> Option<GeometryContext> {
        if !self.calibration.fresh(now, 2.)
            || !self.camera.fresh(now, 0.25)
            || !self.device.fresh(now, 2.)
            || !self.calibrated
            || !matches!(self.device_type.as_str(), "tici" | "tizi" | "mici")
            || !matches!(self.sensor.as_str(), "os04c10" | "ar0231" | "ox03c10")
            || self.rpy.len() != 3
            || !self.rpy.iter().all(|v| v.is_finite())
            || !self.pose.fresh(now, 0.2)
            || !(0. ..=0.2).contains(&(now - self.pose_timestamp_ns as f64 / 1e9))
            || !self.inputs_ok
            || !self.posenet_ok
            || !self.sensors_ok
            || !self.angular_valid
            || !self.orientation_valid
            || self.angular.len() != 3
            || self.angular_std.len() != 3
            || !self
                .angular
                .iter()
                .chain(&self.angular_std)
                .all(|v| v.is_finite())
            || self.angular_std.iter().any(|v| *v < 0.)
        {
            return None;
        }
        let rpy: [f64; 3] = self.rpy.as_slice().try_into().ok()?;
        let rotation = openpilot_calibrationd::orientation::rotation(rpy);
        let yaw = (rotation[0][2] * self.angular[0]
            + rotation[1][2] * self.angular[1]
            + rotation[2][2] * self.angular[2])
            .to_degrees();
        let std = (self.angular_std[0] * self.angular_std[0]
            + self.angular_std[1] * self.angular_std[1]
            + self.angular_std[2] * self.angular_std[2])
            .sqrt()
            .to_degrees();
        let rate_uncertain = !std.is_finite() || std > 2.;
        Some(GeometryContext {
            focal: focal(&self.sensor)?,
            rpy,
            turning: yaw.abs() > 1.5 || rate_uncertain,
            yaw_deg_s: yaw.is_finite().then_some(yaw),
            rate_uncertain,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_full_road_camera_uses_its_scaled_focal() {
        assert_eq!(super::focal("os04c10"), Some(1141.5));
        let scaled = super::focal("ox03c10").unwrap();
        assert!((scaled - 1845.91).abs() < 0.01);
        assert_eq!(super::focal("ar0231"), Some(scaled));
        assert_eq!(super::focal("unsupported"), None);
    }

    #[test]
    fn geometry_exposes_finite_yaw_rate_and_clears_nonfinite_overflow() {
        let fresh = super::Service {
            seen: true,
            valid: true,
            alive: true,
            receive_time: 10.,
        };
        let mut context = super::Context {
            calibration: fresh,
            camera: fresh,
            device: fresh,
            pose: fresh,
            calibrated: true,
            device_type: "mici".into(),
            sensor: "os04c10".into(),
            rpy: vec![0., 0., 0.],
            pose_timestamp_ns: 10_000_000_000,
            inputs_ok: true,
            posenet_ok: true,
            sensors_ok: true,
            angular_valid: true,
            orientation_valid: true,
            angular: vec![0., 0., (-1.6_f64).to_radians()],
            angular_std: vec![0.001, 0.001, 0.001],
        };
        let geometry = context.geometry(10.).unwrap();
        assert!(geometry.turning);
        assert!(!geometry.rate_uncertain);
        assert!((geometry.yaw_deg_s.unwrap() - (-1.6)).abs() < 1e-12);

        context.angular[2] = 1e308;
        let overflow = context.geometry(10.).unwrap();
        assert!(overflow.turning);
        assert!(!overflow.rate_uncertain);
        assert_eq!(overflow.yaw_deg_s, None);

        context.angular[2] = 0.;
        context.angular_std[2] = 2.1_f64.to_radians();
        let noisy = context.geometry(10.).unwrap();
        assert!(noisy.turning);
        assert!(noisy.rate_uncertain);

        context.angular_std[2] = 1e308;
        let std_overflow = context.geometry(10.).unwrap();
        assert!(std_overflow.turning);
        assert!(std_overflow.rate_uncertain);
    }
}
