//! Exercise the daemon with an isolated msgq namespace and a fake sysfs tree.
#![cfg(target_os = "linux")]
use nix::{
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use openpilot_bluetooth::{atomic_json, Channel};
use rustix::fs::{flock, FlockOperation};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

const ADDRESS: &str = "02:00:00:00:00:01";

struct Reader(Child);

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "reader transition timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn exclusive_handoff_drops_old_input_and_preserves_settings() {
    let ipc = tempfile::Builder::new()
        .prefix("msgq_bt-test-")
        .tempdir_in("/dev/shm")
        .unwrap();
    let prefix = ipc
        .path()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("msgq_")
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let device = root.join("sysfs/event0/device");
    fs::create_dir_all(device.join("id")).unwrap();
    fs::write(device.join("id/bustype"), "0005").unwrap();
    fs::write(device.join("uniq"), ADDRESS).unwrap();
    fs::write(device.join("name"), "fixture").unwrap();
    // Intentionally omit devices/event0. The per-address error proves that
    // settings were reloaded, without claiming any evdev node.
    let settings = json!({"version":1,"devices":{(ADDRESS):{
        "name":"fixture","profile":"generic","enabled":true,"mapping":{"key:30":"none"}
    }}})
    .to_string();
    let config = root.join("bluetooth.json");
    fs::write(&config, &settings).unwrap();
    let runtime = root.join("runtime");
    fs::create_dir(&runtime).unwrap();
    let status = runtime.join("status.json");
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_openpilot-bluetoothd"));
        cmd.env_clear()
            .current_dir(root)
            .env("HOME", root)
            .env("OPENPILOT_PREFIX", prefix)
            .env("SIMULATION", "1")
            .args([
                "--runtime-root",
                "runtime",
                "--config",
                "bluetooth.json",
                "--sysfs",
                "sysfs",
                "--devices",
                "devices",
            ]);
        cmd
    };
    let refuse_duplicate = || {
        let out = command().args(["--frames", "1"]).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("os error 11"));
    };
    let lock = || {
        let file = File::create(runtime.join("reader.lock")).unwrap();
        flock(&file, FlockOperation::NonBlockingLockExclusive).unwrap();
        file
    };
    let start = || {
        let mut reader = Reader(command().spawn().unwrap());
        wait_until(|| {
            assert!(reader.0.try_wait().unwrap().is_none());
            read(&status)["errors"][ADDRESS].is_string()
        });
        let state = read(&status);
        assert_eq!(state["grabbed"], json!([]));
        assert_eq!(state["last_event"], Value::Null);
        assert_eq!(state["last_events"], json!({}));
        assert_eq!(state["recent_events"], json!([]));
        for channel in Channel::ALL {
            assert_eq!(
                read(&runtime.join(channel.filename())),
                json!({"events":[]})
            );
        }
        reader
    };

    // Same exclusive flock and file protocol as Python's run_reader.
    let previous = lock();
    refuse_duplicate();
    atomic_json(&status, &json!({"stopped":true})).unwrap();
    drop(previous);

    // Fail after acquiring the lock, before attaching the subscriber.
    let failed = command()
        .env("OPENPILOT_PREFIX", format!("{prefix}-missing"))
        .args(["--frames", "1"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert_eq!(read(&status)["stopped"], true);
    let mut first = start();
    refuse_duplicate();
    first.0.kill().unwrap();
    assert_eq!(first.0.wait().unwrap().signal(), Some(libc::SIGKILL));

    // Simulate input records left behind by a killed reader.
    let stale = json!({"id":"previous","button":"key:30","action":"none"});
    atomic_json(
        &status,
        &json!({"last_event":stale,"recent_events":[stale]}),
    )
    .unwrap();
    for channel in Channel::ALL {
        atomic_json(
            &runtime.join(channel.filename()),
            &json!({"events":[stale]}),
        )
        .unwrap();
    }
    let mut restarted = start();
    kill(
        Pid::from_raw(restarted.0.id().try_into().unwrap()),
        Signal::SIGINT,
    )
    .unwrap();
    wait_until(|| restarted.0.try_wait().unwrap().is_some());
    assert_eq!(restarted.0.wait().unwrap().signal(), Some(libc::SIGINT));
    assert_eq!(read(&status)["stopped"], true);

    let _restored = lock();
    refuse_duplicate();
    assert_eq!(fs::read_to_string(config).unwrap(), settings);
}
