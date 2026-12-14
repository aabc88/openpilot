//! Shared process utilities. Each service links only the libraries it uses.

use std::{
    io,
    process::{Command, Output},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn nanos() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}
pub fn seconds() -> f64 {
    nanos() as f64 * 1e-9
}

// Bound device utilities even if their daemon stops responding.
pub fn command(timeout: u32, program: &str, args: &[&str]) -> io::Result<Output> {
    Command::new("timeout")
        .args(["-k", "1", &timeout.to_string(), program])
        .args(args)
        .output()
}
pub struct Stop(Arc<AtomicBool>);
impl Stop {
    pub fn install() -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            signal_hook::flag::register(sig, stop.clone())?;
        }
        Ok(Self(stop))
    }
    pub fn requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub fn wait(&self, mut d: Duration) {
        while !d.is_zero() && !self.requested() {
            let step = d.min(Duration::from_millis(50));
            std::thread::sleep(step);
            d -= step;
        }
    }
}
