use crate::{
    image,
    manifest::{self, Paths},
    Error, Observer,
};
use openpilot_process_supervision::CapturedCommand;
use std::{
    ffi::OsString,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
};

const UNBOOTABLE_SLOT_ERROR: &str = "Unable to mark the target AGNOS slot unbootable";

fn validate_unbootable_slot(slot: u32) -> Result<(), Error> {
    if matches!(slot, 0 | 1) {
        Ok(())
    } else {
        Err(Error::Contract(UNBOOTABLE_SLOT_ERROR.into()))
    }
}

fn ensure_unbootable_status(status: ExitStatus) -> Result<(), Error> {
    if status.success() {
        Ok(())
    } else {
        Err(Error::Contract(UNBOOTABLE_SLOT_ERROR.into()))
    }
}

pub trait Commands {
    fn abctl(&mut self, args: &[&str], merged: bool) -> Result<(bool, String), Error>;
    fn set_unbootable(&mut self, slot: u32) -> Result<(), Error>;
}
pub struct NativeCommands {
    pub launcher: PathBuf,
    pub abctl: PathBuf,
}
impl NativeCommands {
    fn command(&self, argv: Vec<OsString>) -> Result<CapturedCommand, Error> {
        Ok(CapturedCommand {
            launcher: self.launcher.clone(),
            cwd: std::env::current_dir()?,
            argv,
        })
    }
}
impl Commands for NativeCommands {
    fn abctl(&mut self, args: &[&str], merged: bool) -> Result<(bool, String), Error> {
        let mut output = tempfile::tempfile()?;
        let mut argv = vec![self.abctl.clone().into_os_string()];
        argv.extend(args.iter().map(OsString::from));
        let stderr = if merged {
            output.try_clone()?.into()
        } else {
            Stdio::inherit()
        };
        let mut child = self
            .command(argv)?
            .spawn_redirected(output.try_clone()?.into(), stderr)?;
        let status = child.process.wait()?;
        output.seek(SeekFrom::Start(0))?;
        let mut text = String::new();
        output.read_to_string(&mut text)?;
        Ok((status.success(), text))
    }
    fn set_unbootable(&mut self, slot: u32) -> Result<(), Error> {
        validate_unbootable_slot(slot)?;
        let mut child = self
            .command(vec![
                "/bin/sh".into(),
                "-c".into(),
                "\"$0\" --set_unbootable \"$1\"".into(),
                self.abctl.clone().into_os_string(),
                slot.to_string().into(),
            ])?
            .spawn_inherited()?;
        let status = child.process.wait()?;
        ensure_unbootable_status(status)
    }
}
pub fn target_slot(commands: &mut dyn Commands) -> Result<u32, Error> {
    let (success, slot) = commands.abctl(&["--boot_slot"], false)?;
    if !success {
        return Err(Error::Contract("abctl --boot_slot failed".into()));
    }
    match slot.trim() {
        "_a" => Ok(1),
        "_b" => Ok(0),
        _ => Err(Error::Contract(
            "Unable to identify the running AGNOS slot".into(),
        )),
    }
}
pub fn verify(paths: &Paths, manifest: &Path, slot: u32) -> Result<bool, Error> {
    manifest::slot_suffix(slot)?;
    for partition in manifest::load(manifest)? {
        if !image::verify(paths, slot, &partition, false)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn flash(
    paths: &Paths,
    manifest: &Path,
    slot: u32,
    standalone: bool,
    retry_network: bool,
    commands: &mut dyn Commands,
    observer: &mut dyn Observer,
) -> Result<(), Error> {
    validate_unbootable_slot(slot)?;
    let partitions = manifest::load(manifest)?;
    observer.log("info", &format!("Target slot {slot}"));
    commands.set_unbootable(slot)?;
    for partition in partitions {
        let mut attempt = 1;
        loop {
            match image::flash(paths, slot, &partition, standalone, observer) {
                Ok(()) => break,
                Err(Error::Request {
                    class,
                    message: _,
                    transient,
                }) => {
                    observer.log("exception", "Failed");
                    let waiting = retry_network && transient;
                    if attempt >= 5 && !waiting {
                        return Err(Error::Contract(format!("Download failed after {attempt} attempts. Check the connection or update server, then Retry.")));
                    }
                    observer.log(
                        "info",
                        &format!(
                            "Failed to download {}, retrying (attempt {attempt}): {class}",
                            partition.name
                        ),
                    );
                    observer.progress(
                        if waiting {
                            "Waiting for internet"
                        } else {
                            "Retrying download"
                        },
                        0,
                    );
                    observer.sleep(10);
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
    observer.log("info", &format!("AGNOS ready on slot {slot}"));
    Ok(())
}
pub fn swap(
    paths: &Paths,
    manifest: &Path,
    slot: u32,
    commands: &mut dyn Commands,
    observer: &mut dyn Observer,
) -> Result<(), Error> {
    swap_with_before_activate(paths, manifest, slot, commands, observer, None)
}
pub fn swap_with_before_activate(
    paths: &Paths,
    manifest: &Path,
    slot: u32,
    commands: &mut dyn Commands,
    observer: &mut dyn Observer,
    mut before_activate: Option<&mut dyn FnMut() -> Result<(), Error>>,
) -> Result<(), Error> {
    manifest::slot_suffix(slot)?;
    for partition in manifest::load(manifest)? {
        if !partition.full_check {
            image::clear_hash(paths, slot, &partition)?;
        }
    }
    let mut last = String::new();
    for attempt in 1..=5 {
        if let Some(hook) = before_activate.as_deref_mut() {
            hook()?;
        }
        observer.progress(&format!("Switching boot slot {attempt}/5"), 100);
        let (_, output) = commands.abctl(&["--set_active", &slot.to_string()], true)?;
        last = output;
        if !last.contains("No such file or directory") && last.contains("lun as boot lun") {
            observer.log("info", &format!("Swap successful {last}"));
            return Ok(());
        }
        observer.log("error", &format!("Swap failed ({attempt}/5): {last}"));
        if attempt < 5 {
            observer.sleep(1);
        }
    }
    Err(Error::Contract(format!(
        "Failed to switch boot slot after 5 attempts: {}",
        last.trim()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, fs, process::Command};

    #[derive(Default)]
    struct FakeCommands {
        abctl_responses: VecDeque<(bool, String)>,
        abctl_calls: Vec<(Vec<String>, bool)>,
        unbootable_calls: Vec<u32>,
        fail_unbootable: bool,
    }

    impl Commands for FakeCommands {
        fn abctl(&mut self, args: &[&str], merged: bool) -> Result<(bool, String), Error> {
            self.abctl_calls
                .push((args.iter().map(|arg| (*arg).to_owned()).collect(), merged));
            Ok(self
                .abctl_responses
                .pop_front()
                .unwrap_or_else(|| (true, String::new())))
        }
        fn set_unbootable(&mut self, slot: u32) -> Result<(), Error> {
            self.unbootable_calls.push(slot);
            if self.fail_unbootable {
                return Err(Error::Contract(UNBOOTABLE_SLOT_ERROR.into()));
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeObserver {
        events: Vec<String>,
    }

    impl Observer for FakeObserver {
        fn log(&mut self, level: &str, text: &str) {
            self.events.push(format!("log:{level}:{text}"));
        }
        fn progress(&mut self, stage: &str, progress: i64) {
            self.events.push(format!("progress:{stage}:{progress}"));
        }
        fn sleep(&mut self, seconds: u64) {
            self.events.push(format!("sleep:{seconds}"));
        }
    }

    #[test]
    fn target_slot_maps_active_slot_and_rejects_invalid_output() {
        for (raw, expected) in [("_a", 1), (" _a\n", 1), ("_b", 0), ("\t_b\r\n", 0)] {
            let mut commands = FakeCommands {
                abctl_responses: VecDeque::from([(true, raw.into())]),
                ..Default::default()
            };
            assert_eq!(target_slot(&mut commands).unwrap(), expected, "raw={raw:?}");
        }

        for invalid in ["", "   ", "_c", "_a _b", "unknown", "0", "1"] {
            let mut commands = FakeCommands {
                abctl_responses: VecDeque::from([(true, invalid.into())]),
                ..Default::default()
            };
            let error = target_slot(&mut commands).unwrap_err();
            assert!(
                matches!(error, Error::Contract(ref msg) if msg == "Unable to identify the running AGNOS slot"),
                "invalid={invalid:?}, got {error:?}"
            );
        }

        let mut failed = FakeCommands {
            abctl_responses: VecDeque::from([(false, "_a".into())]),
            ..Default::default()
        };
        let error = target_slot(&mut failed).unwrap_err();
        assert!(matches!(error, Error::Contract(ref msg) if msg == "abctl --boot_slot failed"));
    }

    #[test]
    fn set_unbootable_checks_exit_status_and_validates_slot() {
        let ok_status = Command::new("/bin/sh").args(["-c", "exit 0"]).status().unwrap();
        assert!(ensure_unbootable_status(ok_status).is_ok());

        let err_status = Command::new("/bin/sh").args(["-c", "exit 1"]).status().unwrap();
        let error = ensure_unbootable_status(err_status).unwrap_err();
        assert!(matches!(error, Error::Contract(ref msg) if msg == UNBOOTABLE_SLOT_ERROR));

        let mut native = NativeCommands {
            launcher: PathBuf::from("/nonexistent/must-not-spawn"),
            abctl: PathBuf::from("/nonexistent/abctl"),
        };
        for bad_slot in [2, 3, u32::MAX] {
            let error = native.set_unbootable(bad_slot).unwrap_err();
            assert!(
                matches!(error, Error::Contract(ref msg) if msg == UNBOOTABLE_SLOT_ERROR),
                "bad_slot={bad_slot}, got {error:?}"
            );
        }
    }

    #[test]
    fn flash_rejects_invalid_slot_and_propagates_set_unbootable_error() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = temp.path().join("agnos.json");
        fs::write(
            &manifest,
            r#"[{"name":"boot","size":4,"hash_raw":"abcd","hash":"abcd","full_check":true,"sparse":false,"url":"https://example.invalid/boot.xz"}]"#,
        )
        .unwrap();
        let paths = Paths {
            cache: temp.path().join("cache"),
            confirmation: temp.path().join("confirmed"),
            lock: temp.path().join("lock"),
            partitions: temp.path().join("partitions"),
            caibx_url: "https://example.invalid/".into(),
        };

        let mut commands = FakeCommands::default();
        let mut observer = FakeObserver::default();
        let error = flash(&paths, &manifest, 2, true, false, &mut commands, &mut observer).unwrap_err();
        assert!(matches!(error, Error::Contract(ref msg) if msg == UNBOOTABLE_SLOT_ERROR));
        assert!(commands.unbootable_calls.is_empty());

        let mut failing = FakeCommands {
            fail_unbootable: true,
            ..Default::default()
        };
        let mut observer = FakeObserver::default();
        let error = flash(&paths, &manifest, 1, true, false, &mut failing, &mut observer).unwrap_err();
        assert!(matches!(error, Error::Contract(ref msg) if msg == UNBOOTABLE_SLOT_ERROR));
        assert_eq!(failing.unbootable_calls, vec![1]);
    }

    #[test]
    fn swap_validates_slot_and_runs_before_activate_before_every_attempt() {
        let temp = tempfile::tempdir().unwrap();
        let manifest = temp.path().join("agnos.json");
        fs::write(&manifest, "[]").unwrap();
        let paths = Paths {
            cache: temp.path().join("cache"),
            confirmation: temp.path().join("confirmed"),
            lock: temp.path().join("lock"),
            partitions: temp.path().join("partitions"),
            caibx_url: "https://example.invalid/".into(),
        };

        // Invalid slot is rejected before calling hook or abctl.
        let mut commands = FakeCommands::default();
        let mut observer = FakeObserver::default();
        let mut hook_calls = 0;
        let mut hook = || -> Result<(), Error> {
            hook_calls += 1;
            Ok(())
        };
        let error = swap_with_before_activate(
            &paths,
            &manifest,
            2,
            &mut commands,
            &mut observer,
            Some(&mut hook),
        )
        .unwrap_err();
        assert!(matches!(error, Error::Contract(ref msg) if msg == "invalid boot slot"));
        assert_eq!(hook_calls, 0);
        assert!(commands.abctl_calls.is_empty());

        // Hook runs before every attempt until swap succeeds.
        let mut commands = FakeCommands {
            abctl_responses: VecDeque::from([
                (false, "No such file or directory".into()),
                (true, "Set slot 1 lun as boot lun".into()),
            ]),
            ..Default::default()
        };
        let mut observer = FakeObserver::default();
        let mut attempts = 0;
        let mut hook = || -> Result<(), Error> {
            attempts += 1;
            Ok(())
        };
        swap_with_before_activate(
            &paths,
            &manifest,
            1,
            &mut commands,
            &mut observer,
            Some(&mut hook),
        )
        .unwrap();
        assert_eq!(attempts, 2);
        assert_eq!(commands.abctl_calls.len(), 2);

        // Hook failure aborts immediately without invoking abctl.
        let mut commands = FakeCommands::default();
        let mut observer = FakeObserver::default();
        let mut failing_hook = || -> Result<(), Error> {
            Err(Error::Contract("pre-activate veto".into()))
        };
        let error = swap_with_before_activate(
            &paths,
            &manifest,
            1,
            &mut commands,
            &mut observer,
            Some(&mut failing_hook),
        )
        .unwrap_err();
        assert!(matches!(error, Error::Contract(ref msg) if msg == "pre-activate veto"));
        assert!(commands.abctl_calls.is_empty());
        assert!(observer.events.is_empty());
    }
}
