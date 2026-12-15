use openpilot_cereal::log_capnp::event;
use openpilot_msgq::{Publisher, Subscriber};
use openpilot_params::{Params, CLEAR_ON_MANAGER_START};
use openpilot_proclogd::clock::Clock;
use openpilot_proclogd::{wire::encode_snapshot, PROC_LOG_QUEUE_SIZE};
use openpilot_runtime_core::procfs::{Collector, SamplingClock};
use std::{
    env,
    error::Error,
    fs,
    io::{self, Write},
    num::NonZeroU64,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const HELP: &str = "openpilot-proclogd 0.1.0\nBounded experimental procLog producer; production selection is unchanged.\n\nModes (choose one):\n  --stdout                 Write concatenated canonical Event messages\n  --output-dir DIR         Publish procLog-NNNN.capnp files after capture, without overwriting\n  --publish                Publish to procLog in an isolated namespace\n  --self-test              Check isolated msgq and temporary Params storage\n\nOptions:\n  --frames N               1..300 messages (default 10)\n  --interval-ms N          0..60000 milliseconds (default 2000 = 0.5 Hz)\n  --proc-root DIR          procfs root (default /proc)\n  --help                   Show this help\n  --version                Show version\n\nIPC requires OPENPILOT_PREFIX=rust-probe-NAME and an existing\n/dev/shm/msgq_rust-probe-NAME directory. Never use a production namespace.\n";

enum Mode {
    Stdout,
    Files(PathBuf),
    Publish,
    SelfTest,
}
struct Options {
    mode: Mode,
    root: PathBuf,
    frames: u32,
    interval: Duration,
}

fn options() -> Result<Option<Options>, Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let mut mode = None;
    let mut root = PathBuf::from("/proc");
    let mut frames = 10;
    let mut milliseconds = 2000;
    while let Some(arg) = args.next() {
        let selection = match arg.as_str() {
            "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "--version" => {
                println!("openpilot-proclogd {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--stdout" => Some(Mode::Stdout),
            "--publish" => Some(Mode::Publish),
            "--self-test" => Some(Mode::SelfTest),
            "--output-dir" => Some(Mode::Files(
                args.next().ok_or("missing output directory")?.into(),
            )),
            "--proc-root" => {
                root = args.next().ok_or("missing proc root")?.into();
                None
            }
            "--frames" => {
                frames = args.next().ok_or("missing frame count")?.parse()?;
                None
            }
            "--interval-ms" => {
                milliseconds = args.next().ok_or("missing interval")?.parse()?;
                None
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        };
        if let Some(selection) = selection {
            if mode.is_some() {
                return Err("choose exactly one output mode".into());
            }
            mode = Some(selection);
        }
    }
    if !(1..=300).contains(&frames) || milliseconds > 60_000 {
        return Err("frames or interval is outside the allowed range".into());
    }
    Ok(Some(Options {
        mode: mode.ok_or("choose an output mode; see --help")?,
        root,
        frames,
        interval: Duration::from_millis(milliseconds),
    }))
}

fn collector(root: &std::path::Path) -> Result<Collector, Box<dyn Error>> {
    Ok(Collector::new(
        root,
        NonZeroU64::new(rustix::param::clock_ticks_per_second())
            .ok_or("invalid clock tick rate")?,
        NonZeroU64::new(u64::try_from(rustix::param::page_size())?).ok_or("invalid page size")?,
    ))
}

fn timestamp() -> Result<u64, Box<dyn Error>> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec)?
        .checked_mul(1_000_000_000)
        .and_then(|seconds| seconds.checked_add(u64::try_from(now.tv_nsec).ok()?))
        .ok_or_else(|| "monotonic timestamp overflow".into())
}

fn self_test(root: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let temporary = tempfile::tempdir()?;
    let params = Params::open(temporary.path(), "probe")?;
    let payload = [0, 255, 1, 0, 42];
    params.put("CarParams", &payload)?;
    if params.get("CarParams")?.as_deref() != Some(payload.as_slice()) {
        return Err("Params binary mismatch".into());
    }
    params.clear(CLEAR_ON_MANAGER_START)?;
    if params.get("CarParams")?.is_some() {
        return Err("Params clear failed".into());
    }
    let mut publisher = Publisher::with_capacity("rustSelfTest", PROC_LOG_QUEUE_SIZE)?;
    let mut subscriber = Subscriber::with_capacity("rustSelfTest", false, PROC_LOG_QUEUE_SIZE)?;
    let timestamp = timestamp()?;
    let snapshot = collector(root)?.snapshot_with_clock(&Clock)?;
    let bytes = encode_snapshot(&snapshot, timestamp)?;
    publisher.send(&bytes)?;
    let received = subscriber
        .receive(Duration::from_secs(1))?
        .ok_or("msgq receive timeout")?;
    if received != bytes {
        return Err("msgq payload mismatch".into());
    }
    let reader = capnp::serialize::read_message(received.as_slice(), Default::default())?;
    let event = reader.get_root::<event::Reader>()?;
    if !event.get_valid() || !matches!(event.which()?, event::ProcLog(_)) {
        return Err("invalid procLog event".into());
    }
    println!(
        "PASS: temporary Params, isolated msgq, canonical procLog ({} processes)",
        snapshot.processes.len()
    );
    Ok(())
}

// Keep incomplete captures out of the numbered namespace. Dropping the batch
// on write/sync failure also makes retrying the same directory possible.
#[derive(Default)]
struct Capture {
    pending: Vec<(tempfile::TempPath, PathBuf)>,
}

impl Capture {
    fn stage(&mut self, destination: PathBuf, bytes: &[u8]) -> io::Result<()> {
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let parent = destination.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        self.pending.push((file.into_temp_path(), destination));
        Ok(())
    }

    fn publish(self) -> io::Result<()> {
        // Each rename is atomic. A concurrent writer may still win a name
        // during publication. Never replace or unlink another writer's file.
        for (temp, destination) in self.pending {
            temp.persist_noclobber(destination).map_err(|e| e.error)?;
        }
        Ok(())
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let Some(options) = options()? else {
        return Ok(());
    };
    if matches!(options.mode, Mode::SelfTest) {
        return self_test(&options.root);
    }
    let mut publisher = if matches!(options.mode, Mode::Publish) {
        Some(Publisher::with_capacity("procLog", PROC_LOG_QUEUE_SIZE)?)
    } else {
        None
    };
    if let Some(publisher) = &mut publisher {
        let limit = Instant::now() + Duration::from_secs(3);
        while !publisher.readers_caught_up() {
            if Instant::now() >= limit {
                return Err("no isolated subscriber connected within 3 seconds".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    if let Mode::Files(directory) = &options.mode {
        fs::create_dir_all(directory)?;
    }
    let mut collector = collector(&options.root)?;
    let mut output = io::stdout().lock();
    let mut capture = Capture::default();
    let mut deadline = Instant::now();
    for frame in 0..options.frames {
        while Instant::now() < deadline {
            collector.smaps_step(&Clock);
            let sampling_wait = Duration::from_nanos(
                collector
                    .smaps_next_step_ns()
                    .saturating_sub(Clock.monotonic_ns()),
            );
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(sampling_wait),
            );
        }
        let publication_started = Instant::now();
        let timestamp = timestamp()?;
        let snapshot = collector.snapshot_with_clock(&Clock)?;
        if !snapshot.warnings.is_empty() {
            eprintln!("collection warnings: {:?}", snapshot.warnings);
        }
        let bytes = encode_snapshot(&snapshot, timestamp)?;
        match &options.mode {
            Mode::Stdout => {
                output.write_all(&bytes)?;
                output.flush()?;
            }
            Mode::Files(directory) => {
                capture.stage(directory.join(format!("procLog-{frame:04}.capnp")), &bytes)?;
            }
            Mode::Publish => publisher
                .as_mut()
                .ok_or("missing publisher")?
                .send(&bytes)?,
            Mode::SelfTest => unreachable!(),
        }
        deadline = publication_started + options.interval;
    }
    capture.publish()?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::BrokenPipe) =>
        {
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("openpilot-proclogd: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_capture_keeps_previous_files_and_can_retry() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("procLog-0000.capnp");
        let second = dir.path().join("procLog-0001.capnp");
        fs::write(&second, b"existing")?;
        let mut batch = Capture::default();
        batch.stage(first.clone(), b"partial")?;
        assert_eq!(
            batch.stage(second.clone(), b"bad").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(batch);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        assert_eq!(fs::read(second)?, b"existing");
        let mut retry = Capture::default();
        retry.stage(first.clone(), b"complete")?;
        assert!(!first.exists());
        retry.publish()?;
        assert_eq!(fs::read(first)?, b"complete");
        Ok(())
    }

    #[test]
    fn competing_writer_cannot_be_overwritten() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("procLog-0000.capnp");
        let mut batch = Capture::default();
        batch.stage(target.clone(), b"mine")?;
        fs::write(&target, b"theirs")?;
        assert_eq!(
            batch.publish().unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(target)?, b"theirs");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}
