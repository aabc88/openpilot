use crate::{
    logging,
    state::{self, Shared, Stop},
    Error,
};
use openpilot_logging::record::{Level, Record};
use std::{
    os::unix::process::ExitStatusExt,
    process::{Child, Command},
    time::Duration,
};

struct ChildOwner(Child);
impl Drop for ChildOwner {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = i32::try_from(self.0.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw);
        if let Some(pid) = pid {
            if let Err(error) = rustix::process::kill_process(pid, rustix::process::Signal::INT) {
                eprintln!("athena supervisor: signal: {error}");
            }
        }
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(35) {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Err(error) = self.0.kill() {
            eprintln!("athena supervisor: kill: {error}");
        }
        if let Err(error) = self.0.wait() {
            eprintln!("athena supervisor: reap: {error}");
        }
    }
}
pub fn run(shared: &Shared, stop: &Stop) -> Result<(), Error> {
    run_with_connect(shared, stop, openpilot_registration::comma_connect_enabled())
}
pub fn run_with_connect(shared: &Shared, stop: &Stop, connect_enabled: bool) -> Result<(), Error> {
    if !connect_enabled {
        return Ok(());
    }
    logging::bind(shared)?;
    let mut logger = shared.factory.logger();
    let context = logger.context_snapshot()?.to_json()?;
    let result = (|| {
        while !stop.requested() {
            logger.emit(
                openpilot_logging::log_site!(),
                Record::text(Level::Info, "starting athena daemon".into()),
            )?;
            let mut child = ChildOwner(
                Command::new(std::env::current_exe()?.with_file_name("openpilot-athenad"))
                    .env("ATHENA_LOG_CONTEXT", &context)
                    .spawn()?,
            );
            loop {
                if let Some(status) = child.0.try_wait()? {
                    logging::event(
                        &mut logger,
                        "athenad exited",
                        serde_json::json!({"exitcode":status.code().unwrap_or_else(||-status.signal().unwrap_or(0))}),
                    )?;
                    break;
                }
                if stop.requested() {
                    break;
                }
                stop.wait(Duration::from_millis(20));
            }
            drop(child);
            stop.wait(Duration::from_secs(5));
        }
        Ok::<(), Error>(())
    })();
    if let Err(error) = result {
        logging::failure(&mut logger, "manage_athenad.exception", &error);
    }
    state::remove(&shared.params, "AthenadPid")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_exits_cleanly_without_touching_pid_when_comma_connect_disabled() {
        let root = tempfile::tempdir().unwrap();
        let shared = Shared {
            config: state::Config {
                host: "wss://unused.invalid".into(),
                handlers: 0,
                log_root: root.path().join("routes"),
                swaglog_root: root.path().join("swaglog"),
                stats_root: root.path().join("stats"),
                persist_root: root.path().join("persist"),
                basedir: root.path().into(),
                process_launcher: root.path().join("unused-launcher"),
                pc: true,
            },
            params: openpilot_params::Params::open(&root.path().join("params"), "d").unwrap(),
            uploads: Default::default(),
            available: Default::default(),
            factory: openpilot_logging::producer::Factory::new(format!(
                "ipc://{}",
                root.path().join("unused-log.sock").display()
            ))
            .unwrap(),
            proxies: Default::default(),
            requests: Default::default(),
            replies: Default::default(),
            low_priority: Default::default(),
            log_responses: Default::default(),
            upload_agent: crate::http_socket::agent(),
            attributes: Default::default(),
        };
        shared.params.put("AthenadPid", b"12345").unwrap();
        run_with_connect(&shared, &Stop::default(), false).unwrap();
        assert_eq!(
            shared.params.get("AthenadPid").unwrap().as_deref(),
            Some(b"12345".as_slice())
        );
    }
}
