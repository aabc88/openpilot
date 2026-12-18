mod capture;
mod clock;
mod clocks;
mod failure;
mod model;
mod paths;
mod services;
mod spinner;
mod system;
use clocks::BootClocksGuard;
use paths::acquire;
pub use paths::Paths;
use services::{background, model_update, recovery};
use spinner::BootSpinner;

use crate::{handoff, overlay, package::Manifest, watchdog::Server, Error};
use std::{
    env,
    fs::{self, File},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

fn pause(duration: Duration, stopped: &AtomicBool) {
    let until = Instant::now() + duration;
    while !stopped.load(Ordering::Relaxed) && Instant::now() < until {
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait(stopped: &AtomicBool) {
    while !stopped.load(Ordering::Relaxed) {
        pause(Duration::from_secs(1), stopped);
    }
}

fn error_screen(paths: &Paths, message: &str, stopped: &AtomicBool) {
    if let Err(error) = failure::run(paths, message, stopped) {
        eprintln!("startup recovery unavailable: {error}");
    }
}

fn verify_package(repository: &std::path::Path) -> Result<(), Error> {
    verified_package_identity(repository).map(|_| ())
}

fn verified_package_identity(repository: &std::path::Path) -> Result<(String, Option<i64>), Error> {
    // Compiled on this device by rust/tools/device_build.sh, like the original
    // SCons build: the source commit is the identity and there is no package.
    if let Ok(commit) = fs::read(repository.join("rust/.device-built")) {
        use sha2::Digest;
        return Ok((format!("{:x}", sha2::Sha256::digest(commit)), None));
    }
    let (manifest, digest) = Manifest::read_with_digest(repository)?;
    manifest.verify_identity(repository)?;
    manifest.verify(
        repository,
        &[
            "rust/bin/openpilot-launch",
            "rust/bin/openpilot-runtime-install",
            "rust/bin/openpilot-manager",
            "rust/bin/openpilot-process-child",
            "rust/bin/openpilot-reboot",
            "rust/bin/openpilot-startup-recovery",
            "rust/bin/openpilot-ssikssik-recovery",
            "rust/bin/openpilot-ssikssik-web-watchdog",
            "rust/bin/openpilot-ssikssik-server",
            "rust/bin/openpilot-agnos",
            "rust/bin/openpilot-agnos-updater",
            "rust/bin/openpilot-text-window",
            "rust/bin/openpilot-usbgpu-model",
        ],
    )?;
    let stamp = if repository.join(".git").try_exists()? {
        None
    } else {
        Some(clock::package_stamp(repository, &manifest)?)
    };
    Ok((digest, stamp))
}

fn check_services(paths: &Paths) -> Result<(), Error> {
    let status = Command::new(paths.binary("openpilot-manager"))
        .args(["--check-services", "--root"])
        .arg(&paths.repository)
        .current_dir(&paths.repository)
        .status()?;
    if !status.success() {
        return Err(Error::Configuration(format!(
            "native service check failed: {status}"
        )));
    }
    Ok(())
}

fn ready(
    paths: &Paths,
    lock: &File,
    stopped: &AtomicBool,
    signals: &mut signal_hook::iterator::Signals,
) -> Result<(), Error> {
    if stopped.load(Ordering::Relaxed) {
        return Ok(());
    }
    let boot_clocks = BootClocksGuard::start(paths);
    let (package_digest, stamp) = verified_package_identity(&paths.repository)?;
    clock::prepare(paths, stamp)?;
    if paths
        .repository
        .join("rust/runtime-manifest.json")
        .try_exists()?
        || paths.repository.join("rust/.device-built").try_exists()?
    {
        check_services(paths)?;
    }
    if env::var("CARROT_WEB_EXTERNAL").is_ok_and(|value| value == "1") {
        background(
            paths,
            "openpilot-ssikssik-web-watchdog",
            vec![paths.repository.clone().into_os_string()],
            "carrot_server.log",
        )?;
    }
    let mut model_spinner = BootSpinner::new(paths);
    let startup_failed = model::prepare(paths, stopped, &mut model_spinner)?;
    model_spinner.close();
    if stopped.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mut model = Command::new(paths.binary("openpilot-usbgpu-model"));
    model.env_remove("CARROT_BIG_MODEL_STARTUP_FAILED");
    if startup_failed {
        model.env("CARROT_BIG_MODEL_STARTUP_FAILED", "1");
    }
    model
        .args(["--boot", "--root"])
        .arg(&paths.repository)
        .arg("--devices")
        .arg(paths.system.join("sys/bus/usb/devices"))
        .arg("--identity-root")
        .arg(&paths.system)
        .current_dir(&paths.repository);
    if !Server(model.spawn()?).finish(stopped)?.success() && !stopped.load(Ordering::Relaxed) {
        return Err(Error::Configuration("native model readiness failed".into()));
    }
    if stopped.load(Ordering::Relaxed) {
        return Ok(());
    }
    let capture = File::create(paths.temporary.join("launch_log"))?;
    let _ = Command::new("tmux")
        .args(["capture-pane", "-pq", "-S-1500"])
        .stdout(Stdio::from(capture))
        .status();
    // Restore saved clock modes and boot fan GPIO before post-boot background tasks and manager/hardwared start.
    drop(boot_clocks);
    model_update(paths)?;
    let mut manager = manager_command(paths, &package_digest, startup_failed)?;
    let capture = capture::Capture::start(
        &mut manager,
        &paths.temporary.join("carrot_startup_failure.log"),
    )?;
    let result = handoff::run_locked_with_signals(manager, lock, stopped, signals);
    capture.finish()?;
    let status = result?;
    if !status.success() && !stopped.load(Ordering::Relaxed) {
        return Err(Error::Configuration(format!(
            "native manager failed: {status}"
        )));
    }
    println!("native manager exited: {status}");
    Ok(())
}

fn manager_command(
    paths: &Paths,
    package_digest: &str,
    startup_failed: bool,
) -> Result<Command, Error> {
    let mut manager = if paths.system.join("AGNOS").is_file() {
        let mut command = Command::new("taskset");
        command
            .args(["-c", "0-3"])
            .arg(paths.binary("openpilot-manager"));
        command
    } else {
        Command::new(paths.binary("openpilot-manager"))
    };
    Manifest::bind_descendant(&mut manager, &paths.repository, package_digest)?;
    manager
        .env("CARROT_STARTUP_RECOVERY", "1")
        .env_remove("CARROT_BIG_MODEL_STARTUP_FAILED")
        .arg("--root")
        .arg(&paths.repository)
        .current_dir(&paths.repository);
    if startup_failed {
        manager.env("CARROT_BIG_MODEL_STARTUP_FAILED", "1");
    }
    Ok(manager)
}

fn needs_device_build(repository: &std::path::Path) -> bool {
    if !repository
        .join("rust/tools/ssikssik_device_build.sh")
        .is_file()
    {
        return false;
    }
    if repository.join("rust/.device-build-pending").is_file() {
        return true;
    }
    if let Ok(built) = fs::read_to_string(repository.join("rust/.device-built")) {
        if let Ok(output) = Command::new("git")
            .args(["-C"])
            .arg(repository)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
        {
            if output.status.success() {
                let head = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !head.is_empty() && built.trim() != head {
                    return true;
                }
            }
        }
    }
    false
}

fn run_device_build(paths: &Paths, stopped: &AtomicBool) -> Result<(), Error> {
    let script = paths.repository.join("rust/tools/ssikssik_device_build.sh");
    let mut command = Command::new("bash");
    command
        .arg(&script)
        .arg("--boot")
        .current_dir(&paths.repository);
    let status = Server(command.spawn()?).finish(stopped)?;
    if !status.success() && !stopped.load(Ordering::Relaxed) {
        return Err(Error::Configuration(format!(
            "on-device Rust build failed: {status}"
        )));
    }
    Ok(())
}

fn handoff_launcher(
    paths: &Paths,
    lock: &File,
    stopped: &AtomicBool,
    signals: &mut signal_hook::iterator::Signals,
) -> Result<(), Error> {
    let temporary = tempfile::NamedTempFile::new_in(&paths.temporary)?;
    serde_json::to_writer(temporary.as_file(), &paths)?;
    let mut command = Command::new(paths.binary("openpilot-launch"));
    command
        .arg("--paths")
        .arg(temporary.path())
        .env_remove("AGNOS_VERSION")
        .current_dir(&paths.repository);
    handoff::run_locked_with_signals(command, lock, stopped, signals)?;
    Ok(())
}

pub fn main() -> Result<(), Error> {
    let mut paths = Paths::default();
    let mut verification_only = false;
    let mut services_only = false;
    let mut boot_clocks_only = false;
    let mut arguments = env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--check-services") => services_only = true,
            Some("--verify-package") => verification_only = true,
            Some("--boot-clocks") => boot_clocks_only = true,
            Some("--paths") => {
                let file = arguments
                    .next()
                    .ok_or_else(|| Error::Configuration("missing paths file".into()))?;
                paths = serde_json::from_reader(File::open(file)?)?;
            }
            Some("--root") => {
                paths.repository = arguments
                    .next()
                    .ok_or_else(|| Error::Configuration("missing repository".into()))?
                    .into()
            }
            Some("--help" | "-h") => {
                println!("usage: openpilot-launch [--root REPOSITORY] [--paths PATHS_JSON] [--verify-package | --check-services | --boot-clocks]");
                return Ok(());
            }
            _ => return Err(Error::Configuration("unexpected launcher argument".into())),
        }
    }
    if boot_clocks_only {
        if verification_only || services_only {
            return Err(Error::Configuration(
                "--boot-clocks cannot be combined with verification modes".into(),
            ));
        }
        return clocks::run_cli(&paths);
    }
    paths.repository = paths.repository.canonicalize()?;
    if services_only {
        if verification_only || paths.repository.join("rust/.device-built").try_exists()? {
            return Err(Error::Configuration("expected standalone package".into()));
        }
        verify_package(&paths.repository)?;
        paths.environment()?;
        return check_services(&paths);
    }
    if verification_only {
        return verify_package(&paths.repository);
    }
    paths.environment()?;
    fs::create_dir_all(&paths.temporary)?;
    let stopped = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, Arc::clone(&stopped))?;
    }
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
    ])?;
    let Some(lock) = acquire(&paths, &stopped)? else {
        if !stopped.load(Ordering::Relaxed) {
            recovery(&paths);
            wait(&stopped);
        }
        return Ok(());
    };
    system::check_platform(&paths)?;
    let staging = paths.data.join("safe_staging");
    let pending_update = overlay::has_pending_update(&paths.repository, &staging);
    let update_clocks = pending_update.then(|| BootClocksGuard::start(&paths));
    let update_spinner =
        pending_update.then(|| BootSpinner::start(&paths, "Applying update..."));
    let spinner_pid = update_spinner.as_ref().and_then(BootSpinner::pid);
    let activation = overlay::activate_with_spinner(&paths.repository, &staging, spinner_pid);
    drop(update_spinner);
    drop(update_clocks);
    let activated = match activation {
        Ok(outcome) => outcome == overlay::Outcome::Activated,
        Err(error) => {
            eprintln!("runtime launcher: update activation failed: {error}");
            recovery(&paths);
            lock.unlock()?;
            error_screen(
                &paths,
                &format!("Update activation failed.\n\n{error}\n\nRecovery: port 6999"),
                &stopped,
            );
            wait(&stopped);
            return Ok(());
        }
    };
    if activated {
        if needs_device_build(&paths.repository) && !stopped.load(Ordering::Relaxed) {
            if let Err(error) = run_device_build(&paths, &stopped) {
                recovery(&paths);
                lock.unlock()?;
                error_screen(
                    &paths,
                    &format!("On-device build failed.\n\n{error}\n\nRecovery: port 6999"),
                    &stopped,
                );
                wait(&stopped);
                return Ok(());
            }
        }
        handoff_launcher(&paths, &lock, &stopped, &mut signals)?;
        return Ok(());
    }
    if needs_device_build(&paths.repository) && !stopped.load(Ordering::Relaxed) {
        if let Err(error) = run_device_build(&paths, &stopped) {
            recovery(&paths);
            lock.unlock()?;
            error_screen(
                &paths,
                &format!("On-device build failed.\n\n{error}\n\nRecovery: port 6999"),
                &stopped,
            );
            wait(&stopped);
            return Ok(());
        }
        handoff_launcher(&paths, &lock, &stopped, &mut signals)?;
        return Ok(());
    }
    recovery(&paths);
    let result = if stopped.load(Ordering::Relaxed) {
        Ok(())
    } else {
        ready(&paths, &lock, &stopped, &mut signals)
    };
    lock.unlock()?;
    if let Err(error) = result {
        error_screen(
            &paths,
            &format!("Native startup failed.\n\n{error}\n\nRecovery: port 6999"),
            &stopped,
        );
    }
    wait(&stopped);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_git_repo(dir: &std::path::Path) -> String {
        for args in [
            &["init", "--quiet"][..],
            &["config", "user.name", "Test"][..],
            &["config", "user.email", "test@example.com"][..],
            &["config", "commit.gpgsign", "false"][..],
        ] {
            assert!(Command::new("git").arg("-C").arg(dir).args(args).status().unwrap().success());
        }
        fs::write(dir.join("README.md"), "v1\n").unwrap();
        assert!(Command::new("git").arg("-C").arg(dir).args(["add", "README.md"]).status().unwrap().success());
        assert!(Command::new("git").arg("-C").arg(dir).args(["commit", "--quiet", "-m", "v1"]).status().unwrap().success());
        let out = Command::new("git").arg("-C").arg(dir).args(["rev-parse", "HEAD"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn needs_device_build_respects_script_pending_marker_and_head_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let sha1 = init_git_repo(repo);
        fs::create_dir_all(repo.join("rust/tools")).unwrap();

        // Without ssikssik_device_build.sh, never triggers even if marker exists.
        fs::write(repo.join("rust/.device-build-pending"), format!("{sha1}\n")).unwrap();
        assert!(!needs_device_build(repo));

        // With script + pending marker -> triggers.
        fs::write(repo.join("rust/tools/ssikssik_device_build.sh"), "#!/usr/bin/env bash\n").unwrap();
        assert!(needs_device_build(repo));
        fs::remove_file(repo.join("rust/.device-build-pending")).unwrap();

        // Packaged checkout (no .device-built, no .device-build-pending) -> does not trigger.
        assert!(!needs_device_build(repo));

        // Device-built checkout matching HEAD -> does not trigger.
        fs::write(repo.join("rust/.device-built"), format!("{sha1}\n")).unwrap();
        assert!(!needs_device_build(repo));

        // Advancing HEAD while .device-built still records sha1 -> triggers incremental rebuild.
        fs::write(repo.join("README.md"), "v2\n").unwrap();
        assert!(Command::new("git").arg("-C").arg(repo).args(["commit", "--quiet", "-am", "v2"]).status().unwrap().success());
        assert!(needs_device_build(repo));
    }

    #[test]
    fn manager_command_uses_little_cores_on_agnos_and_enables_startup_recovery() {
        use std::{collections::BTreeMap, ffi::OsStr};

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let system = dir.path().join("sysroot");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&system).unwrap();
        let paths = Paths {
            repository: repo.clone(),
            system: system.clone(),
            ..Paths::default()
        };
        let digest = "a".repeat(64);
        let binary = paths.binary("openpilot-manager");

        // Non-AGNOS: invoke openpilot-manager directly, still enabling CARROT_STARTUP_RECOVERY=1.
        let non_agnos = manager_command(&paths, &digest, false).unwrap();
        assert_eq!(non_agnos.get_program(), binary.as_os_str());
        assert_eq!(
            non_agnos.get_args().collect::<Vec<_>>(),
            vec![OsStr::new("--root"), repo.as_os_str()]
        );
        assert_eq!(non_agnos.get_current_dir(), Some(repo.as_path()));
        let envs: BTreeMap<&OsStr, Option<&OsStr>> = non_agnos.get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("CARROT_STARTUP_RECOVERY")),
            Some(&Some(OsStr::new("1")))
        );
        assert_eq!(
            envs.get(OsStr::new("CARROT_BIG_MODEL_STARTUP_FAILED")),
            Some(&None)
        );
        assert_eq!(
            envs.get(OsStr::new("CARROT_RUNTIME_MANIFEST_SHA256")),
            Some(&Some(OsStr::new(digest.as_str())))
        );
        assert_eq!(
            envs.get(OsStr::new("CARROT_RUNTIME_ROOT")),
            Some(&Some(repo.as_os_str()))
        );

        // AGNOS: pin manager to little CPUs 0-3 via taskset and keep CARROT_STARTUP_RECOVERY=1.
        fs::write(system.join("AGNOS"), "").unwrap();
        let agnos = manager_command(&paths, &digest, true).unwrap();
        assert_eq!(agnos.get_program(), OsStr::new("taskset"));
        assert_eq!(
            agnos.get_args().collect::<Vec<_>>(),
            vec![
                OsStr::new("-c"),
                OsStr::new("0-3"),
                binary.as_os_str(),
                OsStr::new("--root"),
                repo.as_os_str(),
            ]
        );
        assert_eq!(agnos.get_current_dir(), Some(repo.as_path()));
        let envs: BTreeMap<&OsStr, Option<&OsStr>> = agnos.get_envs().collect();
        assert_eq!(
            envs.get(OsStr::new("CARROT_STARTUP_RECOVERY")),
            Some(&Some(OsStr::new("1")))
        );
        assert_eq!(
            envs.get(OsStr::new("CARROT_BIG_MODEL_STARTUP_FAILED")),
            Some(&Some(OsStr::new("1")))
        );
    }
}
