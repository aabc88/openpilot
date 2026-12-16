//! Boot selection and immutable native model contracts for the ssikssik fork.
use crate::{
    internal_model::{self, Model},
    Error,
};
use openpilot_model_runtime::catalog::{Bundle, Catalog, Dtype, Kind, Metadata};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, path::Path, sync::LazyLock};

#[derive(Deserialize)]
struct Contract {
    sha256: String,
    metadata: Metadata,
}

static CONTRACTS: LazyLock<BTreeMap<String, Contract>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../models.json")).expect("built-in model contracts")
});

#[derive(Deserialize)]
struct Selection {
    boot: String,
    selected: String,
}

// The manager freezes this file before launching modeld. Never consume the
// pending UI selection on a restart in the middle of the same drive.
fn resolve(bytes: &[u8], boot: &str) -> Result<&'static Model, Error> {
    let selection: Selection = serde_json::from_slice(bytes)?;
    if boot.is_empty() || selection.boot != boot || !CONTRACTS.contains_key(&selection.selected) {
        return Err(Error::Contract("missing or stale internal boot selection"));
    }
    internal_model::MODELS
        .iter()
        .find(|model| model.id == selection.selected)
        .ok_or(Error::Contract("unsupported internal boot model"))
}

pub fn selected() -> Result<&'static Model, Error> {
    let root =
        openpilot_ssikssik::internal_model_store().ok_or(Error::Contract("no model directory"))?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    resolve(
        &fs::read(root.join("internal-boot-selection.json"))?,
        boot.trim(),
    )
}

pub fn metadata(id: &str) -> Result<&'static Metadata, Error> {
    CONTRACTS
        .get(id)
        .map(|contract| &contract.metadata)
        .ok_or(Error::Contract("unknown internal model"))
}

fn validate(id: &str, bundle: &Bundle) -> Result<(), Error> {
    let expected = CONTRACTS
        .get(id)
        .ok_or(Error::Contract("unknown internal model"))?;
    let descriptor = &bundle.descriptor;
    let meta = &descriptor.metadata;
    let recurrent = meta.input_shapes.contains_key("state_img_q");
    let packed = if recurrent { 12 } else { 524 };
    if bundle.backend != "qcom-cl"
        || descriptor.kind != Kind::Driving
        || internal_model::identify(bundle).id != id
        || descriptor.sources.get("onnx") != Some(&expected.sha256)
        || meta.model_checkpoint != expected.metadata.model_checkpoint
        || meta.input_shapes != expected.metadata.input_shapes
        || meta.output_shapes != expected.metadata.output_shapes
        || meta.output_slices != expected.metadata.output_slices
        || !descriptor.inputs.iter().any(|t| {
            t.name == "packed_npy_inputs"
                && matches!(t.dtype, Dtype::Float32)
                && t.shape == [packed]
        })
        || !descriptor.outputs.iter().any(|t| {
            t.name == "model"
                && matches!(t.dtype, Dtype::Float32)
                && t.shape == meta.output_shapes["outputs"]
        })
        || ["state_img_q", "state_desire_q", "state_feat_q"]
            .iter()
            .any(|name| {
                let input = descriptor.inputs.iter().find(|t| t.name == *name);
                input.map(|t| &t.shape) != meta.input_shapes.get(*name)
                    || input.is_some_and(|t| match *name {
                        "state_img_q" => !matches!(t.dtype, Dtype::Uint8),
                        _ => !matches!(t.dtype, Dtype::Float32),
                    })
            })
    {
        return Err(Error::Contract(
            "internal model identity or tensor layout mismatch",
        ));
    }
    Ok(())
}

pub fn load_springbock(base: &Path) -> Result<openpilot_model_runtime::qcom::QcomBundle, Error> {
    if base.file_name() != Some(std::ffi::OsStr::new(internal_model::CD210.directory)) {
        return Err(Error::Contract("expected driving-models base"));
    }
    Ok(openpilot_model_runtime::qcom::QcomBundle::springbock(
        &base.with_file_name("driving-models-springbock"),
    )?)
}

pub fn load(base: &Path, model: &Model) -> Result<Catalog, Error> {
    // The manager passes the original driving-models path. Siblings are
    // compile-time constants and never come from the writable JSON file.
    if base.file_name() != Some(std::ffi::OsStr::new(internal_model::CD210.directory)) {
        return Err(Error::Contract(
            "expected a trusted driving-models base path",
        ));
    }
    let catalog = Catalog::load(&base.with_file_name(model.directory))?;
    let c4 = &catalog.select(Kind::Driving, [1344, 760])?.descriptor;
    if !c4.outputs.iter().any(|t| {
        t.name == "warped" && t.shape == [2, 6, 128, 256] && matches!(t.dtype, Dtype::Uint8)
    }) {
        return Err(Error::Contract("incompatible C4 Jetlink camera layout"));
    }
    for bundle in catalog
        .bundles()
        .iter()
        .filter(|b| b.descriptor.kind == Kind::Driving)
    {
        validate(model.id, bundle)?;
    }
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parameters, runtime::Decoder, usb_model::Controls};
    use openpilot_model_runtime::catalog::Descriptor;
    use serde_json::json;

    #[test]
    fn only_current_boot_and_supported_models_are_accepted() {
        for id in ["cd210", "springbock", "cheddar", "dtr6"] {
            let bytes = serde_json::to_vec(&json!({"boot":"a","selected":id})).unwrap();
            assert_eq!(resolve(&bytes, "a").unwrap().id, id);
            assert!(resolve(&bytes, "b").is_err());
        }
        for invalid in [
            "{}",
            r#"{"boot":"a","selected":"nd"}"#,
            r#"{"boot":"a","selected":"../driving-models"}"#,
            "null",
        ] {
            assert!(resolve(invalid.as_bytes(), "a").is_err());
        }
    }

    fn fixture(id: &str) -> Bundle {
        let models: serde_json::Value =
            serde_json::from_str(include_str!("../models.json")).unwrap();
        let metadata = &models[id]["metadata"];
        let mut inputs = vec![];
        let recurrent = !metadata["input_shapes"]["state_img_q"].is_null();
        if recurrent {
            for name in ["state_img_q", "state_feat_q", "state_desire_q"] {
                inputs.push(
                    json!({"name":name, "dtype":if name=="state_img_q" {"uint8"} else {"float32"},
                    "shape":metadata["input_shapes"][name]}),
                );
            }
        }
        inputs.push(json!({"name":"packed_npy_inputs","dtype":"float32","shape":[if recurrent {12} else {524}]}));
        let descriptor: Descriptor = serde_json::from_value(json!({
            "version":1,"kind":"driving","camera":[1344,760],"inputs":inputs,
            "nv12":{"stride":1,"y_height":1,"uv_height":1,"bytes":2},
            "outputs":[{"name":"model","dtype":"float32","shape":metadata["output_shapes"]["outputs"]}],
            "sources":{"onnx":models[id]["sha256"]},"metadata":metadata
        })).unwrap();
        Bundle {
            descriptor,
            directory: std::path::PathBuf::new(),
            backend: "qcom-cl".into(),
        }
    }

    #[test]
    fn corrupt_values_do_not_advance_internal_prediction() {
        for id in CONTRACTS.keys() {
            let meta = metadata(id).unwrap();
            let mut decoder = Decoder::new(meta).unwrap();
            let mut values = vec![0.; meta.output_shapes["outputs"][1]];
            assert!(decoder.decode(&values[1..]).is_err());
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                values[meta.output_slices["hidden_state"][0]] = bad;
                assert!(decoder.decode(&values).is_err());
            }
        }
    }

    #[test]
    fn dtr6_plan_and_context_are_internal_only() {
        let controls = Controls {
            speed: 12.,
            lateral_time: 0.3,
            longitudinal_time: 0.8,
            ..Default::default()
        };
        let meta = metadata("dtr6").unwrap();
        let mut decoder = Decoder::new(meta).unwrap();
        let local = decoder.internal_controls(controls, 0.15);
        assert_eq!((local.lateral_time, local.longitudinal_time), (12., 0.25));
        let other = Decoder::new(metadata("springbock").unwrap())
            .unwrap()
            .internal_controls(controls, 0.15);
        assert_eq!((other.lateral_time, other.longitudinal_time), (0.3, 0.8));
        let mut values = vec![0.; 6504];
        let start = meta.output_slices["plan"][0];
        values[meta.output_slices["desired_curvature"][0]] = 99.;
        for i in 0..5 {
            values[start + 991 * i] = i as f32;
        }
        for i in [4, 0, 2, 1, 3] {
            let logit = start + 991 * i + 990;
            values[logit] = 10.;
            let prediction = decoder.decode(&values).unwrap();
            assert_eq!(prediction.plan[0][0], i as f32);
            assert_eq!(prediction.direct_curvature, None);
            assert_eq!(prediction.direct_action, None);
            values[logit] = 0.;
        }
    }

    #[test]
    fn stop_threshold_matches_python_without_modifying_storage() {
        let temp = tempfile::tempdir().unwrap();
        let p = openpilot_params::Params::open(temp.path(), "d").unwrap();
        for (raw, expected) in [
            ("0", 0.1),
            ("-1", 0.1),
            ("50", 0.5),
            ("nan", 0.5),
            ("bad", 0.5),
        ] {
            p.put("VEgoStopping", raw.as_bytes()).unwrap();
            assert_eq!(parameters::stopping_speed(&p).unwrap(), expected);
            assert_eq!(p.get("VEgoStopping").unwrap().unwrap(), raw.as_bytes());
        }
    }

    #[test]
    fn recurrent_state_types_are_part_of_the_model_contract() {
        for name in ["state_img_q", "state_desire_q", "state_feat_q"] {
            let mut bundle = fixture("cheddar");
            assert!(validate("cheddar", &bundle).is_ok());
            bundle
                .descriptor
                .inputs
                .iter_mut()
                .find(|input| input.name == name)
                .unwrap()
                .dtype = Dtype::Float16;
            assert!(validate("cheddar", &bundle).is_err(), "{name}");
        }
    }

    #[test]
    fn reject_substitution_even_when_shapes_are_identical() {
        for id in CONTRACTS.keys() {
            let mut bundle = fixture(id);
            for wanted in CONTRACTS.keys() {
                assert_eq!(validate(wanted, &bundle).is_ok(), wanted == id);
            }
            bundle
                .descriptor
                .sources
                .insert("onnx".into(), "0".repeat(64));
            assert!(validate(id, &bundle).is_err());
            let mut bundle = fixture(id);
            bundle
                .descriptor
                .metadata
                .output_slices
                .get_mut("plan")
                .unwrap()[1] -= 1;
            assert!(validate(id, &bundle).is_err());
            let mut bundle = fixture(id);
            bundle.descriptor.inputs.last_mut().unwrap().shape[0] += 1;
            assert!(validate(id, &bundle).is_err());
        }
    }
}
