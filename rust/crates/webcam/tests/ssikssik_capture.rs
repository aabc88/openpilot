#![cfg(feature = "native")]

use openpilot_cereal::log_capnp::event;
use openpilot_webcam::{
    runtime::Camerad,
    selection::{CameraKind, CameraSpec},
};
use std::{env, path::Path};

#[test]
#[ignore = "requires offline-test's generated video and isolated host IPC"]
fn three_cameras_publish_the_entire_clip() -> Result<(), Box<dyn std::error::Error>> {
    assert!(!Path::new("/TICI").exists());
    assert!(env::var("OPENPILOT_PREFIX")?.starts_with("rust-probe-"));
    let clip = env::var("SSIKSSIK_TEST_CLIP")?;
    let kinds = [CameraKind::Road, CameraKind::WideRoad, CameraKind::Driver];
    let specs = kinds
        .iter()
        .map(|&kind| CameraSpec {
            kind,
            id: kind.service().to_owned(),
            device: clip.clone(),
        })
        .collect();
    let mut counts = [0; 3];
    let mut daemon = Camerad::prepare(specs)?;
    let reports = daemon.run(|frame| {
        let i = kinds.iter().position(|&k| k == frame.kind).unwrap();
        assert_eq!(frame.frame_id, counts[i]);
        // The callback receives the encoded camera state after successful NV12 publication.
        let msg =
            capnp::serialize::read_message(&mut &frame.bytes[..], Default::default()).unwrap();
        let root = msg.get_root::<event::Reader>().unwrap();
        assert!(root.get_valid());
        let camera = match (frame.kind, root.which().unwrap()) {
            (CameraKind::Road, event::RoadCameraState(value))
            | (CameraKind::WideRoad, event::WideRoadCameraState(value))
            | (CameraKind::Driver, event::DriverCameraState(value)) => value.unwrap(),
            _ => panic!("wrong camera state"),
        };
        assert_eq!(camera.get_frame_id(), frame.frame_id);
        assert_eq!(camera.get_transform().unwrap().len(), 9);
        counts[i] += 1;
        Ok(())
    })?;
    assert_eq!(reports.len(), 3);
    assert_eq!(counts, [5, 5, 5]);
    Ok(())
}
