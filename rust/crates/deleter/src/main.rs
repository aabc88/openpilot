use openpilot_deleter::{platform, Deleter, Error};
use std::{
    env,
    num::NonZeroU64,
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Options {
    cycles: Option<NonZeroU64>,
    whole_segments: bool,
}

fn options() -> Result<Option<Options>, Error> {
    let mut args = env::args().skip(1);
    let mut opts = Options::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--whole-segments" => opts.whole_segments = true,
            "--cycles" if opts.cycles.is_none() => {
                opts.cycles = Some(
                    args.next()
                        .ok_or(Error::Arguments("missing cycle count"))?
                        .parse()
                        .map_err(|_| Error::Arguments("cycle count must be positive"))?,
                );
            }
            "--help" => {
                println!("openpilot-deleter [--whole-segments] [--cycles N]\nUse --whole-segments for Python retention policy. LOG_ROOT overrides the log directory.");
                return Ok(None);
            }
            _ => return Err(Error::Arguments("unexpected argument")),
        }
    }
    Ok(Some(opts))
}

fn run(opts: Options) -> Result<(), Error> {
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let mut deleter = Deleter::new(&platform::log_root()?);
    if opts.whole_segments {
        deleter = deleter.whole_segments();
    }
    let mut remaining = opts.cycles.map(NonZeroU64::get);
    eprintln!("deleter: ready");
    while !stop.load(Ordering::Relaxed) {
        let step = deleter.tick()?;
        if let Some(count) = &mut remaining {
            *count -= 1;
            if *count == 0 {
                break;
            }
        }
        let until = Instant::now() + step.wait;
        while !stop.load(Ordering::Relaxed) {
            let duration = until.saturating_duration_since(Instant::now());
            if duration.is_zero() {
                break;
            }
            thread::sleep(duration.min(Duration::from_millis(20)));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match openpilot_managed_entry::runtime("openpilot.system.loggerd.deleter", "deleter", || {
        options()
            .and_then(|value| value.map_or(Ok(()), run))
            .map_err(openpilot_managed_entry::StepError::raised)
    }) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("deleter: {error}");
            ExitCode::FAILURE
        }
    }
}
