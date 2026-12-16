use crate::{
    types::{diagonal, Car},
    Error,
};
use capnp::{message::ReaderOptions, serialize};
use openpilot_cereal::log_capnp::event;
use serde_json::value::RawValue;
use std::collections::HashMap;

pub trait Store {
    fn get(&mut self, key: &'static str) -> Option<Vec<u8>>;
    fn put(&mut self, key: &'static str, bytes: Vec<u8>);
    fn remove(&mut self, key: &'static str);
}
impl Store for openpilot_params::Params {
    fn get(&mut self, key: &'static str) -> Option<Vec<u8>> {
        openpilot_params::Params::get(self, key)
            .ok()
            .flatten()
            .filter(|v| !v.is_empty())
    }
    fn put(&mut self, key: &'static str, bytes: Vec<u8>) {
        let _ = openpilot_params::Params::put(self, key, &bytes);
    }
    fn remove(&mut self, key: &'static str) {
        let _ = openpilot_params::Params::remove(self, key);
    }
}

enum Legacy {
    Absent,
    Invalid,
    Values(Result<[f64; 3], ()>),
}
fn legacy(bytes: Option<Vec<u8>>) -> Legacy {
    let Some(bytes) = bytes else {
        return Legacy::Absent;
    };
    let Some(text) = crate::legacy_encoding::decode(&bytes) else {
        return Legacy::Invalid;
    };
    let bytes = text.as_bytes();
    let mut normalized = bytes.to_vec();
    let (mut quoted, mut escaped, mut i) = (false, false, 0);
    while i < bytes.len() {
        let value = bytes[i];
        if quoted {
            if escaped {
                escaped = false;
            } else if value == b'\\' {
                escaped = true;
            } else if value == b'"' {
                quoted = false;
            }
            i += 1;
            continue;
        }
        if value == b'"' {
            quoted = true;
            i += 1;
            continue;
        }
        let replacement = if bytes[i..].starts_with(b"-Infinity") {
            Some((9, b"-1e999999".as_slice()))
        } else if bytes[i..].starts_with(b"Infinity") {
            Some((8, b"1e999999".as_slice()))
        } else if bytes[i..].starts_with(b"NaN") {
            Some((3, b"0.0".as_slice()))
        } else {
            None
        };
        if let Some((length, replacement)) = replacement {
            normalized[i..i + length].copy_from_slice(replacement);
            i += length;
        } else {
            i += 1;
        }
    }
    let Ok(normalized) = std::str::from_utf8(&normalized) else {
        return Legacy::Invalid;
    };
    if serde_json::from_str::<&RawValue>(normalized).is_err() {
        return Legacy::Invalid;
    }
    if normalized.trim() == "null" {
        return Legacy::Absent;
    }
    let Ok(fields) = serde_json::from_str::<HashMap<String, &RawValue>>(normalized) else {
        return Legacy::Values(Err(()));
    };
    let number = |name: &str| -> Result<f64, ()> {
        let field = fields.get(name).ok_or(())?.get();
        let offset = field.as_ptr().addr() - normalized.as_ptr().addr();
        let original = &text[offset..offset + field.len()];
        match original {
            "NaN" => Ok(f64::NAN),
            "Infinity" => Ok(f64::INFINITY),
            "-Infinity" => Ok(f64::NEG_INFINITY),
            _ if original.starts_with(|c: char| c.is_ascii_digit() || c == '-') => {
                let value: f64 = original.parse().map_err(|_| ())?;
                if !original.contains(['.', 'e', 'E']) && !value.is_finite() {
                    return Err(());
                }
                Ok(value)
            }
            _ => Err(()),
        }
    };
    Legacy::Values((|| {
        Ok([
            number("steerRatio")?,
            number("stiffnessFactor")?,
            number("angleOffsetAverageDeg")?,
        ])
    })())
}
pub fn migrate(store: &mut impl Store, time: u64, logs: &mut Vec<(String, String)>) {
    let old = legacy(store.get("LiveParameters"));
    if matches!(old, Legacy::Invalid) {
        logs.push((
            "warning".into(),
            "Failed to cast param LiveParameters from JSON".into(),
        ));
    }
    let current = store.get("LiveParametersV2");
    if current.is_some() {
        return;
    }
    let Legacy::Values(values) = old else {
        return;
    };
    match values {
        Ok([ratio, stiffness, offset]) => {
            let mut message = capnp::message::Builder::new_default();
            let mut root = message.init_root::<event::Builder<'_>>();
            root.set_log_mono_time(time);
            root.set_valid(false);
            let mut parameters = root.init_live_parameters();
            parameters.set_valid(true);
            parameters.set_steer_ratio(ratio as f32);
            parameters.set_stiffness_factor(stiffness as f32);
            parameters.set_angle_offset_average_deg(offset as f32);
            store.put(
                "LiveParametersV2",
                serialize::write_message_to_words(&message),
            );
        }
        Err(()) => {
            logs.push((
                "error".into(),
                "Failed to perform parameter migration: invalid fields".into(),
            ));
            store.remove("LiveParameters");
        }
    }
}
pub struct Initial {
    pub ratio: f64,
    pub stiffness: f64,
    pub offset_degrees: f64,
    pub covariance: Option<Vec<f64>>,
}
fn cached(
    bytes: &[u8],
    previous: &[u8],
    car: &Car,
    debug: bool,
    expected_ratio: f64,
) -> Result<Initial, Error> {
    let mut remaining = bytes;
    let message = serialize::read_message(&mut remaining, ReaderOptions::new())?;
    if !remaining.is_empty() {
        return Err(Error::Contract("trailing data in cached parameters"));
    }
    let root = message.get_root::<event::Reader<'_>>()?;
    let event::LiveParameters(value) = root.which()? else {
        return Err(Error::Contract("cached service"));
    };
    let value = value?;
    let last = crate::wire::car(previous)?;
    if last.fingerprint != car.fingerprint {
        return Err(Error::Contract("Car model mismatch"));
    }
    // A finite value and infinity otherwise pass the relative check (inf <= inf).
    let close = |a: f64, b: f64| {
        a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-6 * a.abs().max(b.abs())
    };
    let stored_ratio = f64::from(value.get_center_to_front_ratio());
    let previous_ratio = if stored_ratio != 0. {
        stored_ratio
    } else {
        last.center_to_front_ratio()
    };
    if !close(last.wheelbase(), car.wheelbase()) || !close(previous_ratio, expected_ratio) {
        return Err(Error::Contract("Vehicle geometry changed"));
    }
    let ratio = f64::from(value.get_steer_ratio());
    if !ratio.is_finite() || !(0.5 * car.ratio <= ratio && ratio <= 2. * car.ratio) {
        return Err(Error::Contract("Invalid starting values"));
    }
    let stiffness = f64::from(value.get_stiffness_factor());
    let offset_degrees = f64::from(value.get_angle_offset_average_deg());
    if !stiffness.is_finite() || !offset_degrees.is_finite() {
        return Err(Error::Contract("Non-finite cached vehicle parameters"));
    }
    let std = value.get_debug_filter_state()?.get_std()?;
    let covariance = if debug && !std.is_empty() {
        if std.len() != 9 || std.iter().any(|v| !v.is_finite() || v < 0.) {
            return Err(Error::Contract("Invalid cached filter deviations"));
        }
        Some(diagonal(&std.iter().collect::<Vec<_>>()))
    } else {
        None
    };
    Ok(Initial {
        ratio,
        stiffness,
        offset_degrees,
        covariance,
    })
}
pub fn retrieve(
    store: &mut impl Store,
    car: &Car,
    replay: bool,
    debug: bool,
    expected_ratio: f64,
    logs: &mut Vec<(String, String)>,
) -> Initial {
    let value = store.get("LiveParametersV2");
    let previous = store.get("CarParamsPrevRoute");
    let mut initial = None;
    if let (Some(value), Some(previous)) = (value, previous) {
        match cached(&value, &previous, car, debug, expected_ratio) {
            Ok(value) => initial = Some(value),
            Err(error) => {
                logs.push((
                    "error".into(),
                    format!("Failed to retrieve initial values: {error}"),
                ));
                store.remove("LiveParametersV2");
            }
        }
    }
    let mut initial = initial.unwrap_or_else(|| {
        logs.push((
            "info".into(),
            "Parameter learner resetting to default values".into(),
        ));
        Initial {
            ratio: car.ratio,
            stiffness: 1.,
            offset_degrees: 0.,
            covariance: None,
        }
    });
    if !replay {
        initial.stiffness = 1.;
    }
    initial
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_cereal::car_capnp::car_params;

    fn car_bytes(wheelbase: f32) -> Vec<u8> {
        let mut cp = capnp::message::Builder::new_default();
        let mut car = cp.init_root::<car_params::Builder<'_>>();
        car.set_steer_ratio(15.);
        car.set_wheelbase(wheelbase);
        car.set_center_to_front(1.5);
        serialize::write_message_to_words(&cp)
    }

    fn learned_bytes(front_ratio: f32) -> Vec<u8> {
        let mut msg = capnp::message::Builder::new_default();
        let mut p = msg.init_root::<event::Builder<'_>>().init_live_parameters();
        p.set_center_to_front_ratio(front_ratio);
        p.set_steer_ratio(16.);
        p.set_stiffness_factor(1.25);
        p.set_angle_offset_average_deg(-0.5);
        serialize::write_message_to_words(&msg)
    }

    #[derive(Default)]
    struct MemoryStore(HashMap<&'static str, Vec<u8>>);

    impl Store for MemoryStore {
        fn get(&mut self, key: &'static str) -> Option<Vec<u8>> {
            self.0.get(key).cloned()
        }
        fn put(&mut self, key: &'static str, bytes: Vec<u8>) {
            self.0.insert(key, bytes);
        }
        fn remove(&mut self, key: &'static str) {
            self.0.remove(key);
        }
    }

    #[test]
    fn corrupt_geometry_discards_only_the_learned_cache() -> Result<(), Error> {
        let car = crate::wire::car(&car_bytes(3.))?;
        for bad in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            for (wheelbase, front, expected) in
                [(bad, 0.5, 0.5), (3., bad, 0.5), (3., 0.5, f64::from(bad))]
            {
                let mut store = MemoryStore::default();
                let previous = car_bytes(wheelbase);
                store.put("CarParamsPrevRoute", previous.clone());
                store.put("LiveParametersV2", learned_bytes(front));
                let init = retrieve(&mut store, &car, true, false, expected, &mut Vec::new());
                assert_eq!(init.ratio, car.ratio);
                assert_eq!(init.stiffness, 1.);
                assert_eq!(init.offset_degrees, 0.);
                assert_eq!(store.get("LiveParametersV2"), None);
                assert_eq!(store.get("CarParamsPrevRoute"), Some(previous));
            }
        }
        Ok(())
    }

    #[test]
    fn matching_geometry_preserves_values_across_restarts() -> Result<(), Error> {
        let previous = car_bytes(3.);
        let car = crate::wire::car(&previous)?;
        // Legacy records omit the ratio and use the previous car geometry.
        for front in [0., 0.5, 0.5000004] {
            let mut store = MemoryStore::default();
            let bytes = learned_bytes(front);
            assert!(cached(&bytes.repeat(2), &previous, &car, false, 0.5).is_err());
            store.put("CarParamsPrevRoute", previous.clone());
            store.put("LiveParametersV2", bytes.clone());
            for replay in [false, true] {
                let init = retrieve(&mut store, &car, replay, false, 0.5, &mut Vec::new());
                assert_eq!(init.ratio, 16.);
                assert_eq!(init.stiffness, if replay { 1.25 } else { 1. });
                assert_eq!(init.offset_degrees, -0.5);
            }
            assert_eq!(store.get("LiveParametersV2"), Some(bytes));
        }
        Ok(())
    }

    #[test]
    fn reject_non_finite_and_wrong_sized_seeds() -> Result<(), Error> {
        let previous = car_bytes(3.);
        let car = crate::wire::car(&previous)?;
        for (angle, n, valid) in [(0., 9, true), (f32::NAN, 9, false), (0., 10, false)] {
            let mut msg = capnp::message::Builder::new_default();
            let mut p = msg.init_root::<event::Builder<'_>>().init_live_parameters();
            p.set_steer_ratio(15.);
            p.set_stiffness_factor(1.);
            p.set_angle_offset_average_deg(angle);
            p.init_debug_filter_state().init_std(n);
            let bytes = serialize::write_message_to_words(&msg);
            assert_eq!(cached(&bytes, &previous, &car, true, 0.5).is_ok(), valid);
        }
        Ok(())
    }

    #[test]
    fn legacy_json_migrates_to_live_parameters_v2_without_overwriting_existing()
    -> Result<(), Error> {
        let previous = car_bytes(3.);
        let car = crate::wire::car(&previous)?;
        let mut store = MemoryStore::default();
        store.put("CarParamsPrevRoute", previous.clone());
        store.put(
            "LiveParameters",
            br#"{"steerRatio": 16.25, "stiffnessFactor": 0.95, "angleOffsetAverageDeg": -0.75}"#
                .to_vec(),
        );

        let mut logs = Vec::new();
        migrate(&mut store, 1234, &mut logs);
        assert!(logs.is_empty());
        let migrated = store
            .get("LiveParametersV2")
            .expect("migrated LiveParametersV2");
        let reader = serialize::read_message(migrated.as_slice(), ReaderOptions::new())?;
        let root = reader.get_root::<event::Reader<'_>>()?;
        assert_eq!(root.get_log_mono_time(), 1234);
        assert!(!root.get_valid());
        let event::LiveParameters(params) = root.which()? else {
            panic!("expected liveParameters");
        };
        let params = params?;
        assert!(params.get_valid());
        assert_eq!(params.get_steer_ratio(), 16.25);
        assert_eq!(params.get_stiffness_factor(), 0.95);
        assert_eq!(params.get_angle_offset_average_deg(), -0.75);

        let init_replay = retrieve(&mut store, &car, true, false, 0.5, &mut Vec::new());
        assert_eq!(init_replay.ratio, 16.25);
        assert!((init_replay.stiffness - f64::from(0.95_f32)).abs() < 1e-12);
        assert_eq!(init_replay.offset_degrees, -0.75);
        let init_live = retrieve(&mut store, &car, false, false, 0.5, &mut Vec::new());
        assert_eq!(init_live.ratio, 16.25);
        assert_eq!(init_live.stiffness, 1.);

        // Existing LiveParametersV2 must not be overwritten by a subsequent migrate().
        store.put(
            "LiveParameters",
            br#"{"steerRatio": 19.0, "stiffnessFactor": 1.1, "angleOffsetAverageDeg": 1.0}"#
                .to_vec(),
        );
        migrate(&mut store, 5678, &mut logs);
        assert_eq!(store.get("LiveParametersV2"), Some(migrated));

        // Null legacy JSON is treated as absent with no error logs.
        let mut null_store = MemoryStore::default();
        null_store.put("LiveParameters", b"null".to_vec());
        let mut null_logs = Vec::new();
        migrate(&mut null_store, 1, &mut null_logs);
        assert!(null_logs.is_empty());
        assert_eq!(null_store.get("LiveParametersV2"), None);

        // Malformed JSON logs a warning and leaves LiveParametersV2 absent.
        let mut corrupt_store = MemoryStore::default();
        corrupt_store.put("LiveParameters", b"{not-json".to_vec());
        let mut corrupt_logs = Vec::new();
        migrate(&mut corrupt_store, 1, &mut corrupt_logs);
        assert!(corrupt_logs.iter().any(|(level, _)| level == "warning"));
        assert_eq!(corrupt_store.get("LiveParametersV2"), None);

        // Valid JSON with missing/non-numeric fields logs an error and removes LiveParameters.
        let mut bad_fields = MemoryStore::default();
        bad_fields.put("LiveParameters", br#"{"steerRatio": "bad"}"#.to_vec());
        let mut field_logs = Vec::new();
        migrate(&mut bad_fields, 1, &mut field_logs);
        assert!(field_logs.iter().any(|(level, _)| level == "error"));
        assert_eq!(bad_fields.get("LiveParameters"), None);
        assert_eq!(bad_fields.get("LiveParametersV2"), None);

        // Python-style NaN in legacy JSON migrates then gets rejected on retrieve().
        let mut nan_store = MemoryStore::default();
        nan_store.put("CarParamsPrevRoute", previous.clone());
        nan_store.put(
            "LiveParameters",
            br#"{"steerRatio": NaN, "stiffnessFactor": 1.0, "angleOffsetAverageDeg": 0.0}"#
                .to_vec(),
        );
        migrate(&mut nan_store, 1, &mut Vec::new());
        assert!(nan_store.get("LiveParametersV2").is_some());
        let init = retrieve(&mut nan_store, &car, true, false, 0.5, &mut Vec::new());
        assert_eq!(init.ratio, car.ratio);
        assert_eq!(nan_store.get("LiveParametersV2"), None);
        assert_eq!(nan_store.get("CarParamsPrevRoute"), Some(previous));
        Ok(())
    }

    #[test]
    fn rejects_non_finite_and_out_of_range_steer_ratio() -> Result<(), Error> {
        let previous = car_bytes(3.);
        let car = crate::wire::car(&previous)?;
        for bad_ratio in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 7.4, 30.1] {
            let mut msg = capnp::message::Builder::new_default();
            {
                let mut p = msg.init_root::<event::Builder<'_>>().init_live_parameters();
                p.set_center_to_front_ratio(0.5);
                p.set_steer_ratio(bad_ratio);
                p.set_stiffness_factor(1.0);
                p.set_angle_offset_average_deg(0.0);
            }
            let bytes = serialize::write_message_to_words(&msg);
            assert!(matches!(
                cached(&bytes, &previous, &car, false, 0.5),
                Err(Error::Contract("Invalid starting values"))
            ));

            let mut store = MemoryStore::default();
            store.put("CarParamsPrevRoute", previous.clone());
            store.put("LiveParametersV2", bytes);
            let init = retrieve(&mut store, &car, true, false, 0.5, &mut Vec::new());
            assert_eq!(init.ratio, car.ratio);
            assert_eq!(init.stiffness, 1.);
            assert_eq!(init.offset_degrees, 0.);
            assert_eq!(store.get("LiveParametersV2"), None);
            assert_eq!(store.get("CarParamsPrevRoute"), Some(previous.clone()));
        }
        Ok(())
    }
}
