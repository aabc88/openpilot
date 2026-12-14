//! Isolated Springbock worker. Only the pinned C4 graph is executable here.
//! The modeld parent owns the camera, desire pulses, Jetlink and the parser.
use std::{
    error::Error,
    io::{self, Read, Write},
};

const FRAME: usize = 1408 * (768 + 384);
const PACKED: usize = 120 + 2 * FRAME;
const OUTPUT: usize = 2580 * 4;
const GRAPH: &str = "e8151dfd7ae49771f58720cd330b573f065f60e884d36b50cc7d4e91fa5e6481";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn info() -> serde_json::Value {
    let models: serde_json::Value =
        serde_json::from_str(include_str!("../../../drivingd/models.json"))
            .expect("built-in contracts");
    let meta = &models["springbock"]["metadata"];
    serde_json::json!({
        "backend":"rust-springbock", "frame_size":FRAME, "input_bytes":PACKED,
        "size":PACKED+OUTPUT, "output_count":OUTPUT/4, "checkpoint":meta["model_checkpoint"],
        "output_slices":meta["output_slices"],
        "layout":{
            "tfm":{"offset":0,"shape":[3,3],"dtype":"float32"},
            "big_tfm":{"offset":36,"shape":[3,3],"dtype":"float32"},
            "desire":{"offset":72,"shape":[8],"dtype":"float32"},
            "traffic_convention":{"offset":104,"shape":[1,2],"dtype":"float32"},
            "action_t":{"offset":112,"shape":[1,2],"dtype":"float32"},
            "img":{"offset":120,"shape":[FRAME],"dtype":"uint8"},
            "big_img":{"offset":120+FRAME,"shape":[FRAME],"dtype":"uint8"}
        }
    })
}

fn validate(out: &[u8]) -> Result<()> {
    if out.len() != OUTPUT
        || !out
            .chunks_exact(4)
            .all(|s| f32::from_le_bytes(s.try_into().unwrap()).is_finite())
    {
        return Err("invalid Springbock prediction".into());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn run() -> Result<()> {
    use openpilot_model_runtime::qcom::{QcomBundle, QcomModel};
    use std::{
        env,
        fs::OpenOptions,
        os::unix::fs::{FileExt, OpenOptionsExt},
    };
    let directory = env::current_exe()?
        .parent()
        .ok_or("missing bundle path")?
        .to_owned();
    let shared = env::args_os().nth(1).ok_or("missing shared file")?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(shared)?;
    let stat = file.metadata()?;
    if !stat.is_file() || stat.len() != 0 {
        return Err("expected new worker file".into());
    }
    let bundle = QcomBundle::load_verified(&directory, GRAPH)?;
    if !bundle.entrypoints().eq(["even", "odd"])
        || bundle.input_size("transforms") != Some(72)
        || bundle.input_size("packed_npy_inputs") != Some(48)
        || bundle.input_size("frames") != Some(2 * FRAME)
        || bundle.output_size("model") != Some(OUTPUT)
    {
        return Err("unexpected Springbock layout".into());
    }
    // SAFETY: the compiled-in digest pins the reviewed a630 graph and all of its
    // executable kernels and weights. No user-supplied digest or entry point.
    let mut gpu = unsafe { QcomModel::from_bundle(bundle, 8)? };
    let mut packed = vec![0u8; PACKED];
    let infer = |gpu: &mut QcomModel, data: &[u8], odd: bool, publish: bool| -> Result<()> {
        gpu.write_input("transforms", &data[..72])?;
        gpu.write_input("packed_npy_inputs", &data[72..120])?;
        gpu.write_input("frames", &data[120..])?;
        // Each submission consumes one bank and writes the other. This is
        // the same buffer exchange as CheddarAdapter.run(), without reading
        // the image and feature histories back through uncached host memory.
        gpu.run_entry(if odd { "odd" } else { "even" })?;
        let raw = gpu.read_output("model")?;
        validate(raw)?;
        if publish {
            file.write_all_at(raw, PACKED as u64)?;
        }
        Ok(())
    };
    gpu.reset_mutable()?;
    for i in 0..3 {
        infer(&mut gpu, &packed, i % 2 != 0, false)?;
    }
    let mut odd = false;
    gpu.reset_mutable()?;
    file.set_len((PACKED + OUTPUT) as u64)?;
    let mut out = io::stdout().lock();
    writeln!(out, "{}", info())?;
    out.flush()?;
    let mut input = io::stdin().lock();
    let mut command = [0];
    while input.read(&mut command)? == 1 {
        match command[0] {
            b'r' => {
                file.read_exact_at(&mut packed, 0)?;
                infer(&mut gpu, &packed, odd, true)?;
                odd = !odd;
                out.write_all(b"1\n")?;
            }
            b'z' => {
                gpu.reset_mutable()?;
                odd = false;
                packed.fill(0);
                file.write_all_at(&packed, 0)?;
                file.write_all_at(&[0; OUTPUT], PACKED as u64)?;
                out.write_all(b"Z\n")?;
            }
            _ => return Err("unknown Springbock command".into()),
        }
        out.flush()?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn main() -> Result<()> {
    run()
}
#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn main() -> Result<()> {
    Err("requires comma 4".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prediction_contract() {
        let mut bytes = vec![0u8; OUTPUT];
        assert!(validate(&bytes).is_ok());
        assert!(validate(&bytes[..OUTPUT - 4]).is_err());
        for value in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            bytes[OUTPUT - 4..].copy_from_slice(&value.to_le_bytes());
            assert!(validate(&bytes).is_err());
        }
    }

    #[test]
    fn shared_layout() {
        let data = info();
        let mut offset = 0;
        for key in [
            "tfm",
            "big_tfm",
            "desire",
            "traffic_convention",
            "action_t",
            "img",
            "big_img",
        ] {
            let spec = &data["layout"][key];
            assert_eq!(spec["offset"], offset);
            let count = spec["shape"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_u64().unwrap())
                .product::<u64>();
            offset += count * if spec["dtype"] == "float32" { 4 } else { 1 };
        }
        assert_eq!(offset, PACKED as u64);
        assert_eq!(data["output_count"], 2580);
        assert_eq!(GRAPH.len(), 64);
    }
}
