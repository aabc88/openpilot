use crate::{startup::BootBoundary, Error};
use std::{fs::File, path::PathBuf, thread::JoinHandle};

/// Native snapshot worker and launcher-owned repository lock. Dropping the
/// worker handle detaches it exactly as the source daemon thread does.
pub struct NativeBoot {
    pub params_directory: PathBuf,
    pub loggerd_directory: PathBuf,
    pub executable: Option<PathBuf>,
    pub launcher: PathBuf,
    pub lock_path: PathBuf,
    pub lock: Option<File>,
    pub worker: Option<JoinHandle<Result<(), openpilot_bootlog::snapshot::Error>>>,
}
impl BootBoundary for NativeBoot {
    fn save_bootlog(&mut self) -> Result<(), Error> {
        let worker = if let Some(installed) = &self.executable {
            openpilot_bootlog::snapshot::save_bootlog_executable(
                &self.params_directory,
                installed,
                &self.launcher,
            )
        } else {
            openpilot_bootlog::snapshot::save_bootlog(
                &self.params_directory,
                &self.loggerd_directory,
                &self.launcher,
            )
        };
        match worker {
            Ok(handle) => {
                self.worker = Some(handle);
            }
            Err(error) => {
                if let openpilot_bootlog::snapshot::Error::Copy { snapshot, .. } = &error {
                    let _ = std::fs::remove_dir_all(snapshot);
                }
                eprintln!("WARNING: save_bootlog failed during manager startup: {error}");
            }
        }
        Ok(())
    }
    fn release_boot_lock(&mut self) -> Result<(), Error> {
        crate::boot_lock::release(&mut self.lock, &self.lock_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_bootlog_failure_does_not_abort_manager_startup() {
        let root = tempfile::tempdir().unwrap();
        let mut boot = NativeBoot {
            params_directory: root.path().join("missing/d"),
            loggerd_directory: root.path().join("loggerd"),
            executable: None,
            launcher: PathBuf::from("/bin/true"),
            lock_path: root.path().join("update.lock"),
            lock: None,
            worker: None,
        };
        boot.save_bootlog().unwrap();
        assert!(boot.worker.is_none());
    }
}
