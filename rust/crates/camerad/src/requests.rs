use crate::startup::FrameSync;
use crate::timing::{CameraEventTiming, TimingSample};
use serde::Serialize;

#[derive(Debug, Clone, Copy)]
pub struct FrameEvent {
    pub request_id: u64,
    pub frame_id: u64,
    pub timestamp: u64,
    pub sof_status: u32,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct FrameMetadata {
    pub slot: usize,
    pub frame_id: u32,
    pub request_id: u32,
    pub timestamp_sof: u64,
    pub timestamp_eof: u64,
    pub processing_time: f32,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub enum Disposition {
    Stale,
    StressSkipped,
    InvalidRequest,
    FrameGap,
    RequestGap,
    FenceFailure,
    Synchronizing,
    Ready,
}

#[derive(Debug)]
pub struct EventResult {
    pub frame: Option<FrameMetadata>,
    pub timing: Option<TimingSample>,
    pub disposition: Disposition,
}

#[derive(Debug, Clone, Copy)]
pub enum StressPoint {
    SkipSof,
    SyncSleep,
    IfeWait,
    BpsWait,
}

#[derive(Debug)]
pub enum Diagnostic<'a> {
    Stale {
        camera: i32,
        event: FrameEvent,
    },
    Timing {
        camera: i32,
        event: FrameEvent,
        received: u64,
        sample: &'a TimingSample,
        previous_frame: u64,
        previous_request: u64,
        last_requeue: u64,
    },
    InvalidReset {
        camera: i32,
    },
    Gap {
        camera: i32,
        frame: bool,
        previous: u64,
        current: u64,
    },
    Requeue {
        camera: i32,
        from: u64,
    },
    SyncFailure {
        camera: i32,
        event: FrameEvent,
    },
    WaitFailure {
        camera: i32,
        point: StressPoint,
        elapsed_ms: f64,
    },
    Synchronization {
        camera: i32,
        event: FrameEvent,
        sync: &'a FrameSync,
    },
}

impl StressPoint {
    pub fn name(self) -> &'static str {
        match self {
            Self::SkipSof => "skipping SOF event",
            Self::SyncSleep => "sync sleep time",
            Self::IfeWait => "IFE sync",
            Self::BpsWait => "BPS sync",
        }
    }
}

pub trait RequestIo {
    type Error: std::error::Error + 'static;
    fn now_ns(&mut self) -> u64;
    fn now_ms(&mut self) -> f64;
    fn diagnostic(&mut self, _: Diagnostic<'_>) {}
    fn clear_req_queue(&mut self) -> Result<(), Self::Error>;
    fn enqueue_frame(&mut self, request: u64) -> Result<(), Self::Error>;
    fn fences(&self, slot: usize) -> (i32, i32);
    fn wait_for_sync(&mut self, fence: i32, timeout_ms: u32) -> bool;
    fn destroy_sync(&mut self, slot: usize) -> Result<(), Self::Error>;
    fn stress(&mut self, point: StressPoint) -> Result<bool, Self::Error>;
    fn sleep_ms(&mut self, millis: u64);
}

/// Immutable owner-captured fence IDs and stress decisions. No camera state is
/// accessed by a wait worker.
#[derive(Debug, Clone, Copy)]
pub struct FrameWait {
    camera: i32,
    ife: i32,
    bps: i32,
    sleep: bool,
    ife_timeout: u32,
    bps_timeout: u32,
}
pub trait WaitIo {
    fn now_ms(&mut self) -> f64;
    fn wait(&mut self, fence: i32, timeout: u32) -> bool;
    fn sleep_ms(&mut self, millis: u64);
    fn failed(&mut self, camera: i32, point: StressPoint, elapsed_ms: f64);
}
impl<T: RequestIo> WaitIo for T {
    fn now_ms(&mut self) -> f64 {
        RequestIo::now_ms(self)
    }
    fn wait(&mut self, fence: i32, timeout: u32) -> bool {
        self.wait_for_sync(fence, timeout)
    }
    fn sleep_ms(&mut self, millis: u64) {
        RequestIo::sleep_ms(self, millis);
    }
    fn failed(&mut self, camera: i32, point: StressPoint, elapsed_ms: f64) {
        self.diagnostic(Diagnostic::WaitFailure {
            camera,
            point,
            elapsed_ms,
        });
    }
}
impl FrameWait {
    pub fn run(self, io: &mut impl WaitIo) -> bool {
        if self.sleep {
            io.sleep_ms(350);
            return false;
        }
        let mut wait = |fence, timeout, point| {
            let start = io.now_ms();
            let result = io.wait(fence, timeout);
            let elapsed = io.now_ms() - start;
            if !result {
                io.failed(self.camera, point, elapsed);
            }
            result
        };
        wait(self.ife, self.ife_timeout, StressPoint::IfeWait)
            && (self.bps == 0 || wait(self.bps, self.bps_timeout, StressPoint::BpsWait))
    }
}
#[derive(Debug)]
pub struct PendingFrame {
    event: FrameEvent,
    result: EventResult,
}
#[derive(Debug)]
pub enum PreparedFrame {
    Complete(EventResult),
    Wait(PendingFrame, FrameWait),
}

#[derive(Debug, thiserror::Error)]
#[error("camera buffer depth must be between 1 and 19, got {0}")]
pub struct InvalidDepth(pub usize);

#[derive(Debug, thiserror::Error)]
pub enum RequestError<E> {
    #[error("camera request I/O failed: {0}")]
    Io(E),
    #[error("missing IFE fence for request {0}")]
    MissingFence(u64),
}

#[derive(Debug, Serialize)]
pub struct CameraRequests {
    camera: i32,
    depth: usize,
    readout_ns: u64,
    staggered: bool,
    pub request_id_last: u64,
    pub last_requeue_ts: u64,
    pub frame_id_raw_last: u64,
    pub invalid_request_count: i32,
    pub skip_expected: bool,
    #[serde(skip)]
    timing: CameraEventTiming,
}

impl CameraRequests {
    pub fn new(
        camera: i32,
        depth: usize,
        readout_ns: u64,
        staggered: bool,
    ) -> Result<Self, InvalidDepth> {
        if !(1..20).contains(&depth) {
            return Err(InvalidDepth(depth));
        }
        Ok(Self {
            camera,
            depth,
            readout_ns,
            staggered,
            request_id_last: 0,
            last_requeue_ts: 0,
            frame_id_raw_last: 0,
            invalid_request_count: 0,
            skip_expected: true,
            timing: CameraEventTiming::default(),
        })
    }

    pub fn start<I: RequestIo>(&mut self, io: &mut I) -> Result<(), RequestError<I::Error>> {
        self.requeue(1, io)
    }

    pub fn handle_event<I: RequestIo>(
        &mut self,
        event: FrameEvent,
        sync: &mut FrameSync,
        io: &mut I,
    ) -> Result<EventResult, RequestError<I::Error>> {
        match self.prepare_event(event, io)? {
            PreparedFrame::Complete(result) => Ok(result),
            PreparedFrame::Wait(pending, wait) => {
                let ready = wait.run(io);
                self.finish_frame(pending, ready, sync, io)
            }
        }
    }

    pub fn prepare_event<I: RequestIo>(
        &mut self,
        event: FrameEvent,
        io: &mut I,
    ) -> Result<PreparedFrame, RequestError<I::Error>> {
        let mut result = EventResult {
            frame: None,
            timing: None,
            disposition: Disposition::Stale,
        };
        if event.timestamp < self.last_requeue_ts {
            io.diagnostic(Diagnostic::Stale {
                camera: self.camera,
                event,
            });
            return Ok(PreparedFrame::Complete(result));
        }
        let received = io.now_ns();
        let timing = self.timing.observe(event.timestamp, received);
        if timing.report {
            io.diagnostic(Diagnostic::Timing {
                camera: self.camera,
                event,
                received,
                sample: &timing,
                previous_frame: self.frame_id_raw_last,
                previous_request: self.request_id_last,
                last_requeue: self.last_requeue_ts,
            });
        }
        result.timing = Some(timing);
        if io.stress(StressPoint::SkipSof).map_err(RequestError::Io)? {
            result.disposition = Disposition::StressSkipped;
            return Ok(PreparedFrame::Complete(result));
        }
        if let Some(disposition) = self.validate(event, io)? {
            result.disposition = disposition;
            return Ok(PreparedFrame::Complete(result));
        }
        if event.request_id == self.request_id_last.wrapping_add(1) {
            self.skip_expected = false;
        }
        self.frame_id_raw_last = event.frame_id;
        self.request_id_last = event.request_id;
        let wait = self.frame_wait(event.request_id, io)?;
        Ok(PreparedFrame::Wait(PendingFrame { event, result }, wait))
    }

    pub fn finish_frame<I: RequestIo>(
        &mut self,
        pending: PendingFrame,
        ready: bool,
        sync: &mut FrameSync,
        io: &mut I,
    ) -> Result<EventResult, RequestError<I::Error>> {
        let PendingFrame { event, mut result } = pending;
        if !ready {
            io.diagnostic(Diagnostic::SyncFailure {
                camera: self.camera,
                event,
            });
            self.requeue(event.request_id.wrapping_add(1), io)?;
            result.disposition = Disposition::FenceFailure;
            return Ok(result);
        }
        let slot = (event.request_id % self.depth as u64) as usize;
        result.disposition = Disposition::Synchronizing;
        let synchronized =
            sync.observe(self.camera, event.frame_id, event.timestamp, self.staggered);
        if !synchronized {
            io.diagnostic(Diagnostic::Synchronization {
                camera: self.camera,
                event,
                sync,
            });
        }
        if synchronized {
            let eof = event.timestamp.wrapping_add(self.readout_ns);
            result.frame = Some(FrameMetadata {
                slot,
                frame_id: sync.frame_id(self.camera, event.frame_id),
                request_id: event.request_id as u32,
                timestamp_sof: event.timestamp,
                timestamp_eof: eof,
                processing_time: (io.now_ns().wrapping_sub(eof) as f64 * 1e-9) as f32,
            });
            result.disposition = Disposition::Ready;
        }
        io.destroy_sync(slot).map_err(RequestError::Io)?;
        io.enqueue_frame(event.request_id.wrapping_add(self.depth as u64))
            .map_err(RequestError::Io)?;
        Ok(result)
    }

    fn validate<I: RequestIo>(
        &mut self,
        event: FrameEvent,
        io: &mut I,
    ) -> Result<Option<Disposition>, RequestError<I::Error>> {
        if event.request_id == 0 {
            let previous = self.invalid_request_count;
            self.invalid_request_count += 1;
            if previous > self.depth as i32 + 2 {
                io.diagnostic(Diagnostic::InvalidReset {
                    camera: self.camera,
                });
                self.requeue(self.request_id_last.wrapping_add(1), io)?;
                self.invalid_request_count = 0;
            }
            return Ok(Some(Disposition::InvalidRequest));
        }
        self.invalid_request_count = 0;
        let gap = if !self.skip_expected && event.frame_id != self.frame_id_raw_last.wrapping_add(1)
        {
            io.diagnostic(Diagnostic::Gap {
                camera: self.camera,
                frame: true,
                previous: self.frame_id_raw_last,
                current: event.frame_id,
            });
            Some(Disposition::FrameGap)
        } else if !self.skip_expected && event.request_id != self.request_id_last.wrapping_add(1) {
            io.diagnostic(Diagnostic::Gap {
                camera: self.camera,
                frame: false,
                previous: self.request_id_last,
                current: event.request_id,
            });
            Some(Disposition::RequestGap)
        } else {
            None
        };
        if gap.is_some() {
            self.requeue(event.request_id.wrapping_add(1), io)?;
        }
        Ok(gap)
    }

    fn requeue<I: RequestIo>(
        &mut self,
        from: u64,
        io: &mut I,
    ) -> Result<(), RequestError<I::Error>> {
        io.diagnostic(Diagnostic::Requeue {
            camera: self.camera,
            from,
        });
        io.clear_req_queue().map_err(RequestError::Io)?;
        self.last_requeue_ts = io.now_ns();
        for request in from..from.wrapping_add(self.depth as u64) {
            io.enqueue_frame(request).map_err(RequestError::Io)?;
        }
        self.skip_expected = true;
        Ok(())
    }

    fn frame_wait<I: RequestIo>(
        &self,
        request: u64,
        io: &mut I,
    ) -> Result<FrameWait, RequestError<I::Error>> {
        let (ife, bps) = io.fences((request % self.depth as u64) as usize);
        if ife == 0 {
            return Err(RequestError::MissingFence(request));
        }
        let sleep = io
            .stress(StressPoint::SyncSleep)
            .map_err(RequestError::Io)?;
        let ife_timeout = if io.stress(StressPoint::IfeWait).map_err(RequestError::Io)? {
            1
        } else {
            100
        };
        let bps_timeout = if io.stress(StressPoint::BpsWait).map_err(RequestError::Io)? {
            1
        } else {
            50
        };
        Ok(FrameWait {
            camera: self.camera,
            ife,
            bps,
            sleep,
            ife_timeout,
            bps_timeout,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct FakeError;
    impl std::fmt::Display for FakeError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("fake request I/O error")
        }
    }
    impl std::error::Error for FakeError {}

    struct FakeIo {
        now_ns: u64,
        clears: usize,
        enqueued: Vec<u64>,
        destroyed: Vec<usize>,
        ife_fence: i32,
        bps_fence: i32,
        sync_ok: bool,
    }
    impl FakeIo {
        fn new(now_ns: u64) -> Self {
            Self {
                now_ns,
                clears: 0,
                enqueued: Vec::new(),
                destroyed: Vec::new(),
                ife_fence: 10,
                bps_fence: 0,
                sync_ok: true,
            }
        }
    }
    impl RequestIo for FakeIo {
        type Error = FakeError;
        fn now_ns(&mut self) -> u64 {
            self.now_ns
        }
        fn now_ms(&mut self) -> f64 {
            self.now_ns as f64 * 1e-6
        }
        fn clear_req_queue(&mut self) -> Result<(), Self::Error> {
            self.clears += 1;
            Ok(())
        }
        fn enqueue_frame(&mut self, request: u64) -> Result<(), Self::Error> {
            self.enqueued.push(request);
            Ok(())
        }
        fn fences(&self, _: usize) -> (i32, i32) {
            (self.ife_fence, self.bps_fence)
        }
        fn wait_for_sync(&mut self, _: i32, _: u32) -> bool {
            self.sync_ok
        }
        fn destroy_sync(&mut self, slot: usize) -> Result<(), Self::Error> {
            self.destroyed.push(slot);
            Ok(())
        }
        fn stress(&mut self, _: StressPoint) -> Result<bool, Self::Error> {
            Ok(false)
        }
        fn sleep_ms(&mut self, _: u64) {}
    }

    fn event(request_id: u64, frame_id: u64, timestamp: u64) -> FrameEvent {
        FrameEvent {
            request_id,
            frame_id,
            timestamp,
            sof_status: 0,
        }
    }

    #[test]
    fn stale_sof_event_is_rejected() {
        let mut req = CameraRequests::new(0, 4, 33_000_000, false).unwrap();
        let mut io = FakeIo::new(1_000_000_000);
        let mut sync = FrameSync::new(1);
        req.start(&mut io).unwrap();
        assert_eq!(req.last_requeue_ts, 1_000_000_000);

        let res = req
            .handle_event(event(1, 1, 999_999_999), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(res.disposition, Disposition::Stale));
        assert!(res.frame.is_none());
        assert!(res.timing.is_none());
        assert_eq!(io.clears, 1);
        assert_eq!(io.enqueued, vec![1, 2, 3, 4]);
    }

    #[test]
    fn invalid_request_requeues_after_more_than_depth_plus_two_zeros() {
        let depth = 4usize;
        let mut req = CameraRequests::new(0, depth, 33_000_000, false).unwrap();
        let mut io = FakeIo::new(1_000_000_000);
        let mut sync = FrameSync::new(1);
        req.start(&mut io).unwrap();

        // First depth + 3 (= 7) zero request_ids have previous = 0..=6 (<= depth + 2): no reset.
        for i in 0..7u64 {
            let ts = 1_000_000_000 + (i + 1) * 50_000_000;
            io.now_ns = ts + 10_000_000;
            let res = req.handle_event(event(0, i + 1, ts), &mut sync, &mut io).unwrap();
            assert!(matches!(res.disposition, Disposition::InvalidRequest));
            assert_eq!(io.clears, 1);
            assert_eq!(req.invalid_request_count, (i + 1) as i32);
        }

        // Next zero has previous = 7 > depth + 2 (= 6): requeues from request_id_last + 1 and resets count.
        let ts = 1_400_000_000;
        io.now_ns = ts + 10_000_000;
        let res = req.handle_event(event(0, 8, ts), &mut sync, &mut io).unwrap();
        assert!(matches!(res.disposition, Disposition::InvalidRequest));
        assert_eq!(io.clears, 2);
        assert_eq!(req.invalid_request_count, 0);
        assert_eq!(io.enqueued[4..], [1, 2, 3, 4]);
    }

    #[test]
    fn frame_gap_and_request_gap_requeue_and_clear_skip_expected_on_consecutive_requests() {
        let mut req = CameraRequests::new(0, 4, 33_000_000, false).unwrap();
        let mut io = FakeIo::new(1_000_000_000);
        let mut sync = FrameSync::new(1);
        req.start(&mut io).unwrap();
        assert!(req.skip_expected);

        // Request 1 follows request_id_last (0) -> clears skip_expected.
        io.now_ns = 1_060_000_000;
        let r1 = req
            .handle_event(event(1, 10, 1_050_000_000), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(r1.disposition, Disposition::Synchronizing));
        assert!(!req.skip_expected);

        // Frame gap (10 -> 12) triggers FrameGap requeue from request_id + 1 (= 3) and sets skip_expected.
        io.now_ns = 1_110_000_000;
        let before = io.enqueued.len();
        let r2 = req
            .handle_event(event(2, 12, 1_100_000_000), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(r2.disposition, Disposition::FrameGap));
        assert!(req.skip_expected);
        assert_eq!(io.clears, 2);
        assert_eq!(io.enqueued[before..], [3, 4, 5, 6]);

        // Recovery event (req 3, frame 13) accepted with skip_expected=true; next consecutive req 4 clears skip_expected.
        io.now_ns = 1_160_000_000;
        let r3 = req
            .handle_event(event(3, 13, 1_150_000_000), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(r3.disposition, Disposition::Ready));
        assert!(req.skip_expected);

        io.now_ns = 1_210_000_000;
        let r4 = req
            .handle_event(event(4, 14, 1_200_000_000), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(r4.disposition, Disposition::Ready));
        assert!(!req.skip_expected);

        // Request gap (4 -> 6 with consecutive frame 15) triggers RequestGap requeue from 7 and sets skip_expected.
        io.now_ns = 1_260_000_000;
        let before = io.enqueued.len();
        let r5 = req
            .handle_event(event(6, 15, 1_250_000_000), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(r5.disposition, Disposition::RequestGap));
        assert!(req.skip_expected);
        assert_eq!(io.clears, 3);
        assert_eq!(io.enqueued[before..], [7, 8, 9, 10]);
    }

    #[test]
    fn fence_failure_requeues_and_missing_fence_errors() {
        let mut req = CameraRequests::new(0, 4, 33_000_000, false).unwrap();
        let mut io = FakeIo::new(1_000_000_000);
        io.sync_ok = false;
        let mut sync = FrameSync::new(1);
        req.start(&mut io).unwrap();

        io.now_ns = 1_060_000_000;
        let res = req
            .handle_event(event(1, 1, 1_050_000_000), &mut sync, &mut io)
            .unwrap();
        assert!(matches!(res.disposition, Disposition::FenceFailure));
        assert!(res.frame.is_none());
        assert_eq!(io.clears, 2);
        assert_eq!(io.enqueued[4..], [2, 3, 4, 5]);
        assert!(io.destroyed.is_empty());
        assert!(req.skip_expected);

        io.ife_fence = 0;
        io.now_ns = 1_110_000_000;
        let err = req
            .handle_event(event(2, 2, 1_100_000_000), &mut sync, &mut io)
            .unwrap_err();
        assert!(matches!(err, RequestError::MissingFence(2)));
    }
}
