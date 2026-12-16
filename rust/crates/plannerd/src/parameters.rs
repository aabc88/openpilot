use crate::Error;

pub trait Parameters {
    fn integer(&mut self, key: &'static str) -> Result<i32, Error>;
    fn float(&mut self, key: &'static str) -> Result<f64, Error>;
    /// Optional integer setting: returns `Ok(None)` when the key is missing or empty.
    fn optional_integer(&mut self, key: &'static str) -> Result<Option<i32>, Error> {
        Ok(Some(self.integer(key)?))
    }
    /// Optional float setting: returns `Ok(None)` when the key is missing or empty.
    fn optional_float(&mut self, key: &'static str) -> Result<Option<f64>, Error> {
        Ok(Some(self.float(key)?))
    }
    fn stopping_speed(&mut self) -> Result<f64, Error> {
        let stored = self.float("VEgoStopping").unwrap_or(f64::NAN);
        Ok(openpilot_control_policy::stopping::speed(stored).meters_per_second)
    }
}
