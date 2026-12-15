//! Publish a synthetic H.264 keyframe to an isolated ARM64 test namespace only.
use openpilot_cereal::log_capnp::{encode_index, event};
use openpilot_messaging::runtime::PubMaster;
use std::{env, fs, path::Path, thread, time::Duration};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if Path::new("/TICI").exists() || !env::var("OPENPILOT_PREFIX")?.starts_with("rust-probe-") {
        return Err("requires an isolated host".into());
    }
    let frame = fs::read(
        env::args_os()
            .nth(1)
            .ok_or("missing 64x64 H.264 keyframe")?,
    )?;
    let topics = ["qRoadEncodeData", "livestreamRoadEncodeData"];
    let mut pm = PubMaster::isolated(&topics)?;
    for id in 0..600 {
        for name in topics {
            let mut msg = capnp::message::Builder::new_default();
            let mut root = msg.init_root::<event::Builder>();
            root.set_valid(true);
            let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
            let ns = u64::try_from(t.tv_sec)? * 1_000_000_000 + u64::try_from(t.tv_nsec)?;
            root.set_log_mono_time(ns);
            let mut video = if name == topics[0] {
                root.init_q_road_encode_data()
            } else {
                root.init_livestream_road_encode_data()
            };
            video.set_width(64);
            video.set_height(64);
            video.set_data(&frame);
            let mut idx = video.init_idx();
            idx.set_type(encode_index::Type::QcameraH264);
            idx.set_frame_id(id);
            idx.set_encode_id(id);
            idx.set_segment_id(id % 80);
            idx.set_segment_num(i32::try_from(id / 80)?);
            idx.set_timestamp_sof(ns);
            idx.set_timestamp_eof(ns);
            idx.set_flags(8);
            idx.set_len(u32::try_from(frame.len())?);
            pm.send(name, &capnp::serialize::write_message_to_words(&msg))?;
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}
