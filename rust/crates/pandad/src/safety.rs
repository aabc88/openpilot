use openpilot_cereal::car_capnp::car_params;
use serde::Serialize;

pub trait Effects {
    type Error;
    fn panda_count(&self) -> usize;
    fn boolean(&mut self, key: &str) -> Result<bool, Self::Error>;
    fn bytes(&mut self, key: &str) -> Result<Vec<u8>, Self::Error>;
    fn put_bool(&mut self, key: &str, value: bool) -> Result<(), Self::Error>;
    fn set_safety(&mut self, panda: usize, model: u16, parameter: u16) -> Result<(), Self::Error>;
    fn set_alternative(&mut self, panda: usize, experience: u16) -> Result<(), Self::Error>;
    fn warning(&mut self, message: &str) -> Result<(), Self::Error>;
}

#[derive(Debug, thiserror::Error)]
pub enum Error<E> {
    #[error("Panda safety effect failed: {0}")]
    Effect(E),
    #[error("invalid Panda safety CarParams: {0}")]
    Cereal(#[from] capnp::Error),
}

#[derive(Default, Serialize)]
pub struct Safety {
    initialized: bool,
    log_once: bool,
    safety_configured: bool,
    prev_obd_multiplexing: bool,
}

impl Safety {
    pub fn configure<E: Effects>(
        &mut self,
        onroad: bool,
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        if onroad && !self.safety_configured {
            self.update_multiplexing(effects)?;
            let bytes = self.fetch_car_params(effects)?;
            if !bytes.is_empty() {
                effects
                    .warning(&format!("got {} bytes CarParams", bytes.len()))
                    .map_err(Error::Effect)?;
                self.set_safety(&bytes, effects)?;
                self.safety_configured = true;
            }
        } else if !onroad {
            self.initialized = false;
            self.safety_configured = false;
            self.log_once = false;
        }
        Ok(())
    }

    fn update_multiplexing<E: Effects>(&mut self, effects: &mut E) -> Result<(), Error<E::Error>> {
        let elm = u16::from(car_params::SafetyModel::Elm327);
        if !self.initialized {
            self.prev_obd_multiplexing = false;
            for index in 0..effects.panda_count() {
                effects.set_safety(index, elm, 1).map_err(Error::Effect)?;
            }
            self.initialized = true;
        }
        let requested = effects
            .boolean("ObdMultiplexingEnabled")
            .map_err(Error::Effect)?;
        if requested != self.prev_obd_multiplexing {
            for index in 0..effects.panda_count() {
                let parameter = u16::from(index > 0 || !requested);
                effects
                    .set_safety(index, elm, parameter)
                    .map_err(Error::Effect)?;
            }
            self.prev_obd_multiplexing = requested;
            effects
                .put_bool("ObdMultiplexingChanged", true)
                .map_err(Error::Effect)?;
        }
        Ok(())
    }

    fn fetch_car_params<E: Effects>(
        &mut self,
        effects: &mut E,
    ) -> Result<Vec<u8>, Error<E::Error>> {
        if !effects
            .boolean("FirmwareQueryDone")
            .map_err(Error::Effect)?
        {
            return Ok(Vec::new());
        }
        if !self.log_once {
            effects
                .warning("Finished FW query, Waiting for params to set safety model")
                .map_err(Error::Effect)?;
            self.log_once = true;
        }
        if !effects.boolean("ControlsReady").map_err(Error::Effect)? {
            return Ok(Vec::new());
        }
        effects.bytes("CarParams").map_err(Error::Effect)
    }

    fn set_safety<E: Effects>(
        &self,
        mut bytes: &[u8],
        effects: &mut E,
    ) -> Result<(), Error<E::Error>> {
        let message = capnp::serialize::read_message_from_flat_slice(
            &mut bytes,
            capnp::message::ReaderOptions::new(),
        )?;
        let params = message.get_root::<car_params::Reader<'_>>()?;
        let configs = params.get_safety_configs()?;
        let alternative = params.get_alternative_experience() as u16;
        for index in 0..effects.panda_count() {
            let (model, parameter) = if index < configs.len() as usize {
                let config = configs.get(index as u32);
                let model = match config.get_safety_model() {
                    Ok(model) => u16::from(model),
                    Err(capnp::NotInSchema(ordinal)) => ordinal,
                };
                (model, config.get_safety_param())
            } else {
                (u16::from(car_params::SafetyModel::Silent), 0)
            };
            effects.warning(&format!("Panda {index}: setting safety model: {model}, param: {parameter}, alternative experience: {alternative}"))
                .map_err(Error::Effect)?;
            effects
                .set_alternative(index, alternative)
                .map_err(Error::Effect)?;
            effects
                .set_safety(index, model, parameter)
                .map_err(Error::Effect)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct MockEffects {
        pandas: usize,
        booleans: HashMap<&'static str, bool>,
        car_params: Vec<u8>,
        put_bools: Vec<(String, bool)>,
        safety_calls: Vec<(usize, u16, u16)>,
        alt_calls: Vec<(usize, u16)>,
        warnings: Vec<String>,
    }

    impl Effects for MockEffects {
        type Error = &'static str;

        fn panda_count(&self) -> usize {
            self.pandas
        }

        fn boolean(&mut self, key: &str) -> Result<bool, Self::Error> {
            Ok(self.booleans.get(key).copied().unwrap_or(false))
        }

        fn bytes(&mut self, key: &str) -> Result<Vec<u8>, Self::Error> {
            assert_eq!(key, "CarParams");
            Ok(self.car_params.clone())
        }

        fn put_bool(&mut self, key: &str, value: bool) -> Result<(), Self::Error> {
            self.put_bools.push((key.to_owned(), value));
            Ok(())
        }

        fn set_safety(
            &mut self,
            panda: usize,
            model: u16,
            parameter: u16,
        ) -> Result<(), Self::Error> {
            self.safety_calls.push((panda, model, parameter));
            Ok(())
        }

        fn set_alternative(&mut self, panda: usize, experience: u16) -> Result<(), Self::Error> {
            self.alt_calls.push((panda, experience));
            Ok(())
        }

        fn warning(&mut self, message: &str) -> Result<(), Self::Error> {
            self.warnings.push(message.to_owned());
            Ok(())
        }
    }

    fn build_car_params(configs: &[(u16, u16)], alternative: i16) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        {
            let mut params = message.init_root::<car_params::Builder<'_>>();
            params.set_alternative_experience(alternative);
            let mut list = params.init_safety_configs(configs.len() as u32);
            for (index, &(model, param)) in configs.iter().enumerate() {
                let mut entry = list.reborrow().get(index as u32);
                crate::state_wire::raw_enum(entry.reborrow().into(), "safetyModel", model).unwrap();
                entry.set_safety_param(param);
            }
        }
        capnp::serialize::write_message_to_words(&message)
    }

    #[test]
    fn multiplexing_initializes_elm327_and_toggles_only_panda_zero() {
        let elm = u16::from(car_params::SafetyModel::Elm327);
        let mut safety = Safety::default();
        let mut fx = MockEffects {
            pandas: 2,
            ..MockEffects::default()
        };

        safety.configure(true, &mut fx).unwrap();
        assert_eq!(fx.safety_calls, vec![(0, elm, 1), (1, elm, 1)]);
        assert!(fx.put_bools.is_empty());

        fx.safety_calls.clear();
        fx.booleans.insert("ObdMultiplexingEnabled", true);
        safety.configure(true, &mut fx).unwrap();
        assert_eq!(fx.safety_calls, vec![(0, elm, 0), (1, elm, 1)]);
        assert_eq!(
            fx.put_bools,
            vec![("ObdMultiplexingChanged".to_owned(), true)]
        );

        // No redundant calls while requested multiplexing state is unchanged.
        fx.safety_calls.clear();
        fx.put_bools.clear();
        safety.configure(true, &mut fx).unwrap();
        assert!(fx.safety_calls.is_empty());
        assert!(fx.put_bools.is_empty());

        fx.booleans.insert("ObdMultiplexingEnabled", false);
        safety.configure(true, &mut fx).unwrap();
        assert_eq!(fx.safety_calls, vec![(0, elm, 1), (1, elm, 1)]);
        assert_eq!(
            fx.put_bools,
            vec![("ObdMultiplexingChanged".to_owned(), true)]
        );
    }

    #[test]
    fn applies_car_params_safety_configs_silences_extra_pandas_and_resets_offroad() {
        let elm = u16::from(car_params::SafetyModel::Elm327);
        let hyundai = u16::from(car_params::SafetyModel::HyundaiCanfd);
        let silent = u16::from(car_params::SafetyModel::Silent);

        let mut safety = Safety::default();
        let mut fx = MockEffects {
            pandas: 2,
            car_params: build_car_params(&[(hyundai, 0x41BD)], 5),
            ..MockEffects::default()
        };
        fx.booleans.insert("FirmwareQueryDone", true);

        // Waiting for ControlsReady logs once and does not apply CarParams yet.
        safety.configure(true, &mut fx).unwrap();
        safety.configure(true, &mut fx).unwrap();
        assert_eq!(fx.safety_calls, vec![(0, elm, 1), (1, elm, 1)]);
        assert!(fx.alt_calls.is_empty());
        assert_eq!(
            fx.warnings
                .iter()
                .filter(|msg| msg.contains("Finished FW query"))
                .count(),
            1
        );

        fx.safety_calls.clear();
        fx.booleans.insert("ControlsReady", true);
        safety.configure(true, &mut fx).unwrap();
        assert_eq!(fx.alt_calls, vec![(0, 5), (1, 5)]);
        assert_eq!(fx.safety_calls, vec![(0, hyundai, 0x41BD), (1, silent, 0)]);

        // Subsequent onroad ticks are no-ops once configured.
        fx.safety_calls.clear();
        fx.alt_calls.clear();
        safety.configure(true, &mut fx).unwrap();
        assert!(fx.safety_calls.is_empty());
        assert!(fx.alt_calls.is_empty());

        // Going offroad resets state so next onroad session re-initializes and re-applies.
        safety.configure(false, &mut fx).unwrap();
        safety.configure(true, &mut fx).unwrap();
        assert_eq!(
            fx.safety_calls,
            vec![(0, elm, 1), (1, elm, 1), (0, hyundai, 0x41BD), (1, silent, 0)]
        );
        assert_eq!(fx.alt_calls, vec![(0, 5), (1, 5)]);
    }

    #[test]
    fn preserves_unknown_safety_model_ordinal_and_rejects_corrupt_car_params() {
        let mut safety = Safety::default();
        let mut fx = MockEffects {
            pandas: 1,
            car_params: build_car_params(&[(999, 0x1234)], -3),
            ..MockEffects::default()
        };
        fx.booleans.insert("FirmwareQueryDone", true);
        fx.booleans.insert("ControlsReady", true);

        safety.configure(true, &mut fx).unwrap();
        let elm = u16::from(car_params::SafetyModel::Elm327);
        assert_eq!(fx.safety_calls, vec![(0, elm, 1), (0, 999, 0x1234)]);
        assert_eq!(fx.alt_calls, vec![(0, (-3_i16) as u16)]);

        let mut corrupt_safety = Safety::default();
        let mut corrupt_fx = MockEffects {
            pandas: 1,
            car_params: vec![0xFF; 5],
            ..MockEffects::default()
        };
        corrupt_fx.booleans.insert("FirmwareQueryDone", true);
        corrupt_fx.booleans.insert("ControlsReady", true);
        assert!(matches!(
            corrupt_safety.configure(true, &mut corrupt_fx),
            Err(Error::Cereal(_))
        ));
    }
}
