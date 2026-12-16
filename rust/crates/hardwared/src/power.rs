use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub struct PowerMonitoring {
    pub last_measurement: Option<f64>,
    pub last_save: f64,
    pub used: f64,
    pub capacity: f64,
    pub voltage: f64,
    pub instant_voltage: f64,
}
#[derive(Debug, Deserialize)]
pub struct Shutdown {
    pub now: f64,
    pub ignition: bool,
    pub in_car: bool,
    pub off_ts: Option<f64>,
    pub started_seen: bool,
    pub max_offroad_minutes: i64,
    pub disable: bool,
    pub force: bool,
}
impl PowerMonitoring {
    pub fn new(capacity: f64) -> Self {
        Self {
            last_measurement: None,
            last_save: 0.,
            used: 0.,
            capacity: capacity.max(3e6),
            voltage: 12e3,
            instant_voltage: 12e3,
        }
    }
    /// Returns the pre-integration capacity to enqueue in Params, every ten seconds.
    pub fn calculate(
        &mut self,
        now: f64,
        voltage: Option<f64>,
        ignition: bool,
        power: f64,
    ) -> (Option<i64>, Option<String>) {
        self.calculate_with(now, voltage, ignition, || Ok(power))
    }
    pub fn calculate_with(
        &mut self,
        now: f64,
        voltage: Option<f64>,
        ignition: bool,
        power: impl FnOnce() -> Result<f64, String>,
    ) -> (Option<i64>, Option<String>) {
        let Some(voltage) = voltage else {
            self.last_measurement = None;
            self.used = 0.;
            return (None, None);
        };
        self.instant_voltage = voltage;
        self.voltage = voltage * 0.011 + self.voltage * (1. - 0.011);
        self.capacity = self.capacity.clamp(0., 30e6);
        let save = if now - self.last_save >= 10. {
            self.last_save = now;
            Some(self.capacity as i64)
        } else {
            None
        };
        let Some(last) = self.last_measurement else {
            self.last_measurement = Some(now);
            return (save, None);
        };
        let elapsed = (now - last) / 3600.;
        if ignition {
            self.used = 0.;
            if elapsed < 0. {
                return (save, Some("Power monitoring calculation failed".into()));
            }
            self.capacity += 45. * 1e6 * elapsed;
            self.last_measurement = Some(now);
        } else {
            let power = match power() {
                Ok(power) => power,
                Err(error) => return (save, Some(error)),
            };
            if last == 0. {
                return (save, None);
            }
            let used = power * 1e6 * elapsed;
            if used < 0. {
                return (save, Some("Integration failed".into()));
            }
            self.used += used;
            self.capacity -= used;
            self.last_measurement = Some(now);
        }
        (save, None)
    }
    pub fn should_shutdown(&self, input: &Shutdown) -> bool {
        let Some(off_ts) = input.off_ts else {
            return false;
        };
        let elapsed = input.now - off_ts;
        let low = self.voltage < 11800. && elapsed > 60.;
        let shutdown =
            (elapsed > input.max_offroad_minutes as f64 * 60. || low || self.capacity <= 0.)
                && !input.ignition
                && !input.disable
                && input.in_car
                && elapsed > 300.;
        (shutdown || input.force) && (input.started_seen || input.now > 3600.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voltage_gap_resets_usage_without_integrating_disconnected_time() {
        let mut power = PowerMonitoring::new(5e6);
        let voltage = Some(12000.);
        assert_eq!(power.calculate(1., voltage, false, 9.), (None, None));
        assert_eq!(
            power.calculate(11., voltage, false, 9.),
            (Some(5_000_000), None)
        );
        assert_eq!((power.used, power.capacity), (25_000., 4_975_000.));
        power.calculate(12., None, false, 9.);
        assert_eq!((power.used, power.last_measurement), (0., None));
        power.calculate(100., voltage, false, 9.);
        assert_eq!(power.capacity, 4_975_000.);
        power.calculate(102., voltage, true, 9.);
        assert_eq!((power.used, power.capacity), (0., 5_000_000.));
    }

    #[test]
    fn low_voltage_shutdown_requires_offroad_delay_and_vehicle_power() {
        let mut power = PowerMonitoring::new(5e6);
        let mut input = Shutdown {
            now: 310.,
            ignition: false,
            in_car: true,
            off_ts: Some(10.),
            started_seen: true,
            max_offroad_minutes: 60,
            disable: false,
            force: false,
        };
        power.voltage = 11799.;
        assert!(!power.should_shutdown(&input));
        input.now += 0.5;
        assert!(power.should_shutdown(&input));
        input.ignition = true;
        assert!(!power.should_shutdown(&input));
        input.ignition = false;
        input.in_car = false;
        assert!(!power.should_shutdown(&input));
        input.in_car = true;
        input.disable = true;
        assert!(!power.should_shutdown(&input));
        input.disable = false;
        power.voltage = 11800.;
        assert!(!power.should_shutdown(&input));
    }

    #[test]
    fn capacity_bounds_floor_clamps_and_error_guards() {
        // Initial capacity floors at CAR_BATTERY_CAPACITY_uWh / 10 (3e6).
        let floor = PowerMonitoring::new(0.);
        assert_eq!(floor.capacity, 3e6);
        let kept = PowerMonitoring::new(10e6);
        assert_eq!(kept.capacity, 10e6);

        // Upper clamp caps pre-integration capacity at 30e6 and saves every >= 10s.
        let mut high = PowerMonitoring::new(30e6);
        assert_eq!(high.calculate(10., Some(12000.), true, 0.), (Some(30_000_000), None));
        assert_eq!(high.calculate(11., Some(12000.), true, 0.), (None, None));
        assert!(high.capacity > 30e6);
        // Next tick clamps back to 30e6 before saving/integrating.
        assert_eq!(high.calculate(20., Some(12000.), true, 0.), (Some(30_000_000), None));

        // Lower clamp floors pre-integration capacity at 0.0 on the following tick.
        let mut low = PowerMonitoring::new(3e6);
        low.capacity = 1000.;
        assert_eq!(low.calculate(1., Some(12000.), false, 4.), (None, None));
        assert_eq!(low.calculate(3601., Some(12000.), false, 4.), (Some(1000), None));
        assert!(low.capacity < 0.);
        assert_eq!(low.calculate(3611., Some(12000.), false, 0.), (Some(0), None));
        assert_eq!(low.capacity, 0.);

        // Negative elapsed time and negative power return errors without corrupting state.
        let mut err_pm = PowerMonitoring::new(5e6);
        err_pm.calculate(100., Some(12000.), true, 0.);
        let (_, neg_ign) = err_pm.calculate(99., Some(12000.), true, 0.);
        assert!(neg_ign.is_some());
        let (_, neg_power) = err_pm.calculate(101., Some(12000.), false, -1.);
        assert!(neg_power.is_some());
        assert_eq!(err_pm.used, 0.);
    }

    #[test]
    fn force_power_down_max_offroad_and_zero_capacity_shutdown_rules() {
        let mut power = PowerMonitoring::new(5e6);
        power.voltage = 12400.;

        // ForcePowerDown bypasses ignition, in_car, disable, and 300s delay,
        // but still requires off_ts.is_some() and (started_seen || now > 3600s).
        let mut force_input = Shutdown {
            now: 3600.,
            ignition: true,
            in_car: false,
            off_ts: Some(3599.),
            started_seen: false,
            max_offroad_minutes: 60,
            disable: true,
            force: true,
        };
        assert!(!power.should_shutdown(&force_input)); // exact 3600.0 is not > 3600.0
        force_input.now = 3600.1;
        assert!(power.should_shutdown(&force_input));
        force_input.now = 50.;
        force_input.started_seen = true;
        assert!(power.should_shutdown(&force_input));
        force_input.off_ts = None;
        assert!(!power.should_shutdown(&force_input));

        // MaxTimeOffroadMin strict > boundary.
        let mut max_time = Shutdown {
            now: 3610.,
            ignition: false,
            in_car: true,
            off_ts: Some(10.),
            started_seen: true,
            max_offroad_minutes: 60,
            disable: false,
            force: false,
        };
        assert!(!power.should_shutdown(&max_time)); // elapsed == 3600 == 60 * 60
        max_time.now = 3610.1;
        assert!(power.should_shutdown(&max_time));

        // Zero capacity triggers shutdown strictly after the 300s offroad delay.
        let mut zero_cap = Shutdown {
            now: 310.,
            ignition: false,
            in_car: true,
            off_ts: Some(10.),
            started_seen: true,
            max_offroad_minutes: 60,
            disable: false,
            force: false,
        };
        power.capacity = 0.1;
        zero_cap.now = 310.1;
        assert!(!power.should_shutdown(&zero_cap));
        power.capacity = 0.;
        zero_cap.now = 310.;
        assert!(!power.should_shutdown(&zero_cap)); // elapsed == 300.0 is not > 300.0
        zero_cap.now = 310.1;
        assert!(power.should_shutdown(&zero_cap));
    }
}
