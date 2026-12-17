use crate::Error;
use openpilot_agnos::{cli::Config, runtime, Observer};
use openpilot_logging::{
    log_site,
    producer::Logger,
    record::{Level, Record},
};
use std::path::Path;
/// Project-owned flashing is supplied by the native AGNOS port (#119).
/// Callers never fall back to the original Python runtime.
pub trait Agnos {
    fn get_target_slot_number(&mut self) -> Result<u32, Error>;
    fn flash_agnos_update(&mut self, manifest: &Path, target_slot: u32) -> Result<(), Error>;
    fn update_agnos(&mut self, manifest: &Path) -> Result<(), Error> {
        let slot = self.get_target_slot_number()?;
        self.flash_agnos_update(manifest, slot)
    }
}
pub struct Native {
    config: Config,
    logger: Logger,
}
impl Native {
    pub fn new(config: Config, logger: Logger) -> Self {
        Self { config, logger }
    }
    fn flash_unlocked(&mut self, manifest: &Path, target_slot: u32) -> Result<(), Error> {
        let mut commands = runtime::NativeCommands {
            launcher: self.config.launcher.clone(),
            abctl: self.config.abctl.clone(),
        };
        let mut observer = BackgroundObserver {
            logger: &mut self.logger,
        };
        // updated.py uses background casync and the bounded download retry policy.
        runtime::flash(
            &self.config.paths,
            manifest,
            target_slot,
            false,
            false,
            &mut commands,
            &mut observer,
        )?;
        Ok(())
    }
}
fn run_locked_update(
    paths: &openpilot_agnos::manifest::Paths,
    get_slot: impl FnOnce() -> Result<u32, Error>,
    flash: impl FnOnce(u32) -> Result<(), Error>,
) -> Result<(), Error> {
    let _lock = openpilot_agnos::manifest::acquire_lock(paths)?;
    let slot = get_slot()?;
    flash(slot)
}
impl Agnos for Native {
    fn get_target_slot_number(&mut self) -> Result<u32, Error> {
        Ok(runtime::target_slot(&mut runtime::NativeCommands {
            launcher: self.config.launcher.clone(),
            abctl: self.config.abctl.clone(),
        })?)
    }
    fn flash_agnos_update(&mut self, manifest: &Path, target_slot: u32) -> Result<(), Error> {
        let _lock = openpilot_agnos::manifest::acquire_lock(&self.config.paths)?;
        self.flash_unlocked(manifest, target_slot)
    }
    fn update_agnos(&mut self, manifest: &Path) -> Result<(), Error> {
        let paths = self.config.paths.clone();
        let launcher = self.config.launcher.clone();
        let abctl = self.config.abctl.clone();
        run_locked_update(
            &paths,
            || {
                Ok(runtime::target_slot(&mut runtime::NativeCommands {
                    launcher,
                    abctl,
                })?)
            },
            |slot| self.flash_unlocked(manifest, slot),
        )
    }
}

struct BackgroundObserver<'a> {
    logger: &'a mut Logger,
}
impl Observer for BackgroundObserver<'_> {
    fn log(&mut self, level: &str, text: &str) {
        let level = match level {
            "error" | "exception" => Level::Error,
            "warning" => Level::Warning,
            "debug" => Level::Debug,
            _ => Level::Info,
        };
        if let Err(error) = self
            .logger
            .emit(log_site!(), Record::text(level, text.into()))
        {
            eprintln!("updated AGNOS logging failed: {error}; {text}");
        }
    }
    fn progress(&mut self, stage: &str, progress: i64) {
        openpilot_agnos::cli::Console.progress(stage, progress);
    }
    fn sleep(&mut self, seconds: u64) {
        openpilot_agnos::cli::Console.sleep(seconds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openpilot_logging::producer::Factory;

    #[test]
    fn native_flash_acquires_agnos_lock_before_flashing() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.lock = temp.path().join("agnos-update.lock");
        config.paths.cache = temp.path().join("cache");
        config.paths.confirmation = temp.path().join("confirmed");
        config.paths.partitions = temp.path().join("partitions");
        let _held = openpilot_agnos::manifest::acquire_lock(&config.paths).unwrap();
        let logger = Factory::new(format!("ipc://{}/log.ipc", temp.path().display()))
            .unwrap()
            .logger();
        let mut native = Native::new(config, logger);
        let error = native
            .flash_agnos_update(&temp.path().join("missing-manifest.json"), 1)
            .unwrap_err();
        assert!(
            matches!(error, Error::Agnos(openpilot_agnos::Error::Contract(ref msg)) if msg.contains("Another AGNOS updater is already running")),
            "expected lock contention error, got {error:?}"
        );
    }

    #[test]
    fn native_update_acquires_lock_before_reading_target_slot() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.lock = temp.path().join("agnos-update.lock");
        config.paths.cache = temp.path().join("cache");
        config.paths.confirmation = temp.path().join("confirmed");
        config.paths.partitions = temp.path().join("partitions");
        config.launcher = temp.path().join("must-not-execute");
        config.abctl = temp.path().join("must-not-execute");
        let _held = openpilot_agnos::manifest::acquire_lock(&config.paths).unwrap();
        let logger = Factory::new(format!("ipc://{}/log.ipc", temp.path().display()))
            .unwrap()
            .logger();
        let mut native = Native::new(config, logger);
        let error = native
            .update_agnos(&temp.path().join("missing-manifest.json"))
            .unwrap_err();
        assert!(
            matches!(error, Error::Agnos(openpilot_agnos::Error::Contract(ref msg)) if msg.contains("Another AGNOS updater is already running")),
            "expected lock contention error before abctl --boot_slot, got {error:?}"
        );
    }

    #[test]
    fn run_locked_update_holds_lock_across_target_slot_and_flash_then_releases() {
        let temp = tempfile::tempdir().unwrap();
        let paths = openpilot_agnos::manifest::Paths {
            lock: temp.path().join("agnos-update.lock"),
            cache: temp.path().join("cache"),
            confirmation: temp.path().join("confirmed"),
            partitions: temp.path().join("partitions"),
            caibx_url: "https://example.invalid/".into(),
        };
        let events = std::cell::RefCell::new(Vec::new());
        run_locked_update(
            &paths,
            || {
                assert!(matches!(
                    openpilot_agnos::manifest::acquire_lock(&paths),
                    Err(openpilot_agnos::Error::Contract(ref msg)) if msg.contains("Another AGNOS updater is already running")
                ));
                events.borrow_mut().push("slot".to_owned());
                Ok(1)
            },
            |slot| {
                assert_eq!(slot, 1);
                assert!(matches!(
                    openpilot_agnos::manifest::acquire_lock(&paths),
                    Err(openpilot_agnos::Error::Contract(ref msg)) if msg.contains("Another AGNOS updater is already running")
                ));
                events.borrow_mut().push(format!("flash:{slot}"));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*events.borrow(), vec!["slot", "flash:1"]);
        // Lock must be released after update finishes.
        let _reacquired = openpilot_agnos::manifest::acquire_lock(&paths).unwrap();
    }
}
