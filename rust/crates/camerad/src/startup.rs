use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct SyncData {
    pub timestamp: u64,
    pub frame_id_offset: u64,
    pub staggered: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct SyncTransition {
    pub synchronized: bool,
    pub timed_out: bool,
}

#[derive(Debug, Serialize)]
pub struct FrameSync {
    enabled_camera_count: usize,
    synced: bool,
    cameras: BTreeMap<i32, SyncData>,
    transition: SyncTransition,
}

impl FrameSync {
    pub fn new(enabled_camera_count: usize) -> Self {
        Self {
            enabled_camera_count,
            synced: false,
            cameras: BTreeMap::new(),
            transition: SyncTransition::default(),
        }
    }

    pub fn observe(&mut self, camera: i32, raw_id: u64, timestamp: u64, staggered: bool) -> bool {
        self.transition = SyncTransition::default();
        if self.synced {
            return true;
        }
        self.cameras.insert(
            camera,
            SyncData {
                timestamp,
                frame_id_offset: raw_id.wrapping_add(1),
                staggered,
            },
        );
        let aligned = self.cameras.iter().all(|(id, data)| {
            let expected = if staggered != data.staggered {
                25_000_000
            } else {
                0
            };
            *id == camera || timestamp.abs_diff(data.timestamp).abs_diff(expected) <= 200_000
        });
        if self.cameras.len() == self.enabled_camera_count && aligned {
            self.synced = true;
            self.transition.synchronized = true;
        }
        if raw_id > 40 {
            self.synced = true;
            self.transition.timed_out = true;
        }
        false
    }

    pub fn frame_id(&mut self, camera: i32, raw_id: u64) -> u32 {
        raw_id.wrapping_sub(self.cameras.entry(camera).or_default().frame_id_offset) as u32
    }

    pub fn is_synced(&self) -> bool {
        self.synced
    }

    pub fn enabled_camera_count(&self) -> usize {
        self.enabled_camera_count
    }

    pub fn cameras(&self) -> &BTreeMap<i32, SyncData> {
        &self.cameras
    }

    pub fn transition(&self) -> SyncTransition {
        self.transition
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_cameras_require_fresh_alignment_after_restart() {
        for epoch in [1_000_000_000, 6_000_000_000] {
            let mut sync = FrameSync::new(3);
            assert!(!sync.observe(0, 3, epoch, false));
            assert!(!sync.observe(1, 2, epoch, false));
            // The staggered camera is just outside the 200 us tolerance.
            assert!(!sync.observe(2, 7, epoch + 25_200_001, true));
            assert!(!sync.is_synced());
            let next = epoch + 50_000_000;
            assert!(!sync.observe(0, 4, next, false));
            assert!(!sync.observe(1, 3, next, false));
            assert!(!sync.observe(2, 8, next + 25_200_000, true));
            assert!(sync.transition().synchronized);
            assert!(!sync.transition().timed_out);
            for (camera, id, delta) in [(0, 5, 0), (1, 4, 0), (2, 9, 25_000_000)] {
                assert!(sync.observe(camera, id, next + 50_000_000 + delta, camera == 2));
                assert_eq!(sync.frame_id(camera, id), 0);
            }
        }
    }

    #[test]
    fn startup_sync_times_out_after_raw_id_40_and_computes_post_timeout_frame_ids() {
        let mut sync = FrameSync::new(3);
        // At raw_id == 40, not yet timed out and not all cameras present.
        assert!(!sync.observe(0, 40, 2_000_000_000, false));
        assert!(!sync.is_synced());
        assert!(!sync.transition().timed_out);
        assert!(!sync.transition().synchronized);

        // At raw_id == 41 (> 40), synchronization times out and locks in offset 42 for camera 0.
        assert!(!sync.observe(0, 41, 2_050_000_000, false));
        assert!(sync.is_synced());
        assert!(sync.transition().timed_out);
        assert!(!sync.transition().synchronized);

        // Subsequent observations report synced and compute post-timeout frame IDs from the offset.
        assert!(sync.observe(0, 42, 2_100_000_000, false));
        assert_eq!(sync.frame_id(0, 42), 0);
        assert_eq!(sync.frame_id(0, 45), 3);

        // A camera that never observed before timeout defaults to offset 0.
        assert!(sync.observe(1, 10, 2_100_000_000, false));
        assert_eq!(sync.frame_id(1, 10), 10);
    }
}
