use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};

pub const CAMERA_GENERATION_LOST: &str = "camera generation lost; restart encoderd";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyReceiveAction {
    Continue,
    Stop,
    GenerationLost,
}

/// Decides how an encoder camera thread should react when
/// `VisionClient::receive_retained()` returns `Ok(None)`.
///
/// When `camerad` restarts with a new VisionIPC `server_id`, `receive_retained`
/// marks the client disconnected (`connected == false`) and returns `Ok(None)`.
/// Signal shutdown across all encoder threads so every V4L2 instance drains and
/// closes cleanly, then exit non-zero so `openpilot-manager` respawns `encoderd`
/// with fresh synchronization and frame-id state.
pub fn handle_empty_receive(
    connected: bool,
    exit: &AtomicBool,
    generation_lost: &AtomicBool,
) -> EmptyReceiveAction {
    if exit.load(Ordering::Acquire) {
        return EmptyReceiveAction::Stop;
    }
    if !connected {
        generation_lost.store(true, Ordering::Release);
        exit.store(true, Ordering::Release);
        return EmptyReceiveAction::GenerationLost;
    }
    EmptyReceiveAction::Continue
}

/// Returns `true` only when a V4L2 dequeue poll timeout represents frames
/// genuinely stuck in-flight in the hardware encoder driver.
pub const fn should_log_poll_timeout(
    idle: bool,
    free_slots: usize,
    input_count: usize,
    pending_extras: usize,
) -> bool {
    !idle && (free_slots < input_count || pending_extras > 0)
}

#[derive(Debug, Serialize)]
pub struct Lifecycle {
    pub segment: i32,
    pub prewarm_pending: bool,
    pub lagging: bool,
    pub on_demand: bool,
    pub segment_length: i32,
}
impl Lifecycle {
    pub fn new(on_demand: bool, segment_length: i32) -> Self {
        Self {
            segment: 0,
            prewarm_pending: on_demand,
            lagging: false,
            on_demand,
            segment_length,
        }
    }
    pub fn matching_frame(&mut self, input: Frame) -> FrameDecision {
        if input.buffer_frame_id != u64::from(input.frame_id) {
            let log_lag = !self.lagging;
            self.lagging = true;
            return FrameDecision {
                log_lag,
                encode: false,
                idle: None,
                rotate: false,
                thumbnail: false,
            };
        }
        self.lagging = false;
        if !input.synced || input.exit {
            return FrameDecision {
                log_lag: false,
                encode: false,
                idle: None,
                rotate: false,
                thumbnail: false,
            };
        }
        let active = !self.on_demand || input.session_active;
        let idle = !active && !self.prewarm_pending;
        if idle {
            return FrameDecision {
                log_lag: false,
                encode: false,
                idle: Some(true),
                rotate: false,
                thumbnail: false,
            };
        }
        let per_segment = self.segment_length.wrapping_mul(20);
        let threshold = self.segment.wrapping_add(1).wrapping_mul(per_segment);
        let threshold =
            u32::from_ne_bytes(threshold.to_ne_bytes()).wrapping_add(input.start_frame_id);
        let rotate = !self.on_demand && self.segment >= 0 && input.frame_id >= threshold;
        FrameDecision {
            log_lag: false,
            encode: true,
            idle: Some(false),
            rotate,
            thumbnail: input.frame_id % 1200 == 100,
        }
    }
    pub fn rotated(&mut self) {
        self.segment = self.segment.wrapping_add(1);
    }
    pub fn encoded(&mut self) {
        self.prewarm_pending = false;
    }
}
#[derive(Clone, Copy)]
pub struct Frame {
    pub buffer_frame_id: u64,
    pub frame_id: u32,
    pub synced: bool,
    pub exit: bool,
    pub session_active: bool,
    pub start_frame_id: u32,
}
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FrameDecision {
    pub log_lag: bool,
    pub encode: bool,
    pub idle: Option<bool>,
    pub rotate: bool,
    pub thumbnail: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_receive_continues_on_normal_timeout_while_connected() {
        let exit = AtomicBool::new(false);
        let generation_lost = AtomicBool::new(false);

        assert_eq!(
            handle_empty_receive(true, &exit, &generation_lost),
            EmptyReceiveAction::Continue
        );
        assert!(!exit.load(Ordering::Acquire));
        assert!(!generation_lost.load(Ordering::Acquire));
    }

    #[test]
    fn empty_receive_triggers_coordinated_shutdown_on_camera_generation_loss() {
        let exit = AtomicBool::new(false);
        let generation_lost = AtomicBool::new(false);

        // First thread detects disconnected VisionIPC client (camerad restarted).
        assert_eq!(
            handle_empty_receive(false, &exit, &generation_lost),
            EmptyReceiveAction::GenerationLost
        );
        assert!(exit.load(Ordering::Acquire));
        assert!(generation_lost.load(Ordering::Acquire));

        // Sibling encoder threads wake up and stop cleanly for V4L2 EOS/close.
        assert_eq!(
            handle_empty_receive(true, &exit, &generation_lost),
            EmptyReceiveAction::Stop
        );
        assert_eq!(
            handle_empty_receive(false, &exit, &generation_lost),
            EmptyReceiveAction::Stop
        );
        assert!(generation_lost.load(Ordering::Acquire));
    }

    #[test]
    fn empty_receive_does_not_flag_generation_loss_during_intentional_exit() {
        let exit = AtomicBool::new(true);
        let generation_lost = AtomicBool::new(false);

        assert_eq!(
            handle_empty_receive(false, &exit, &generation_lost),
            EmptyReceiveAction::Stop
        );
        assert!(!generation_lost.load(Ordering::Acquire));
    }

    #[test]
    fn v4l_poll_timeout_logs_only_when_not_idle_and_frames_in_flight() {
        const INPUT_COUNT: usize = 7;

        // Startup idle state with no buffers queued: suppressed.
        assert!(!should_log_poll_timeout(true, INPUT_COUNT, INPUT_COUNT, 0));
        // Active flag cleared or camera paused with zero in-flight frames: suppressed.
        assert!(!should_log_poll_timeout(false, INPUT_COUNT, INPUT_COUNT, 0));
        // Input buffer still held by V4L2 driver: genuine timeout error.
        assert!(should_log_poll_timeout(
            false,
            INPUT_COUNT - 1,
            INPUT_COUNT,
            0
        ));
        // Input buffer returned, encoded capture packet still pending: genuine timeout error.
        assert!(should_log_poll_timeout(false, INPUT_COUNT, INPUT_COUNT, 1));
        // Both input and output in-flight: genuine timeout error.
        assert!(should_log_poll_timeout(
            false,
            INPUT_COUNT - 2,
            INPUT_COUNT,
            2
        ));
        // Explicitly idle suppresses timeout errors.
        assert!(!should_log_poll_timeout(
            true,
            INPUT_COUNT - 1,
            INPUT_COUNT,
            1
        ));
    }
}
