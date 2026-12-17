//! Parking gate for Jetlink UI settings (`openpilot/jetlink_park.py` & `jetlink.py:editable`).
use crate::context::Context;
use std::path::Path;

pub const SHM_ROOT: &str = openpilot_jetlink::park::SHM_ROOT;
pub const PARK_FILE: &str = openpilot_jetlink::park::PARK_FILE;
pub const REQUEST_FILE: &str = openpilot_jetlink::park::REQUEST_FILE;
pub const DONE_FILE: &str = openpilot_jetlink::park::DONE_FILE;
pub const TTL_NS: u64 = openpilot_jetlink::park::TTL_NS;

/// Pure editable predicate: offroad (`!started`) or inside the fresh parking window.
pub fn editable_with(started: bool, in_park: bool) -> bool {
    !started || in_park
}

/// Whether Jetlink settings may be edited right now (`!ui.started || jetlink_park::in_park()`).
pub fn editable(context: &Context) -> bool {
    editable_with(context.ui.borrow().started, in_park())
}

pub fn in_park() -> bool {
    openpilot_jetlink::park::in_park()
}

pub fn in_park_in(dir: &Path, now_ns: u64) -> bool {
    openpilot_jetlink::park::in_park_in(dir, now_ns)
}

pub fn request() -> Option<u64> {
    openpilot_jetlink::park::request()
}

pub fn request_in(dir: &Path, now_ns: u64) -> Option<u64> {
    openpilot_jetlink::park::request_in(dir, now_ns)
}
