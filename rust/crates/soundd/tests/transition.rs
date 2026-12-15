//! Host-only switchback test. Python and the C PortAudio recorder are test fixtures.
#![cfg(target_os = "linux")]

use openpilot_cereal::{car_capnp::car_control::h_u_d_control::AudibleAlert, log_capnp::event};
use openpilot_messaging::runtime::PubMaster;
use openpilot_params::Params;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const BLOCK: usize = 4096 * size_of::<f32>();
const SETTINGS: [(&str, &str); 5] = [
    ("SoundLanguageSetting", "ko"),
    ("SoundTtsPack", "2"),
    ("SoundChimePack", "1"),
    ("SoundVolumeAdjust", "83"),
    ("SoundVolumeAdjustEngage", "65"),
];

struct Directory(PathBuf);
impl Directory {
    fn new(path: PathBuf) -> Result<Self> {
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Owner(Child);
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn prompt(bus: &mut PubMaster) -> Result<()> {
    let mut msg = capnp::message::Builder::new_default();
    let mut root = msg.init_root::<event::Builder>();
    root.set_valid(true);
    root.init_selfdrive_state()
        .set_alert_sound(AudibleAlert::Prompt);
    bus.send(
        "selfdriveState",
        &capnp::serialize::write_message_to_words(&msg),
    )?;
    Ok(())
}

fn wait_until(owner: &mut Owner, ready: impl Fn() -> bool) -> Result<()> {
    let start = Instant::now();
    while !ready() {
        assert!(owner.0.try_wait()?.is_none(), "soundd exited early");
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "missing audio callback"
        );
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn wav(root: &Path, pack: &str, value: i16) -> Result<()> {
    let dir = root.join(pack);
    fs::create_dir(&dir)?;
    // Mono 48 kHz PCM16. Distinct one-sample impulses detect a lost pack setting.
    let mut data = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data\x02\0\0\0".to_vec();
    data.extend(value.to_le_bytes());
    fs::write(dir.join("prompt.wav"), data)?;
    Ok(())
}

#[test]
fn switch_sound_owner_after_failed_start_stream_loss_and_crash() -> Result<()> {
    assert!(!Path::new("/TICI").exists() && !Path::new("/AGNOS").exists());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let prefix = format!("rust-probe-soundd-{}", std::process::id());
    let _ipc = Directory::new(PathBuf::from(format!("/dev/shm/msgq_{prefix}")))?;
    let temp = Directory::new(env::temp_dir().join(&prefix))?;
    let root = &temp.0;
    // This integration executable contains one test. Set up the isolated bus
    // before creating any messaging handles, service processes or callbacks.
    env::set_var("OPENPILOT_PREFIX", &prefix);
    let mut bus = PubMaster::isolated(&["selfdriveState"])?;
    let params = Params::open(root, &prefix)?;
    for (key, value) in SETTINGS {
        params.put(key, value.as_bytes())?;
    }
    wav(root, "sounds_eng", -8192)?;
    wav(root, "sounds_chime_v1", 16384)?;
    let library = root.join("recorder.so");
    assert!(Command::new("cc")
        .args(["-std=c11", "-shared", "-fPIC", "-pthread", "-o"])
        .arg(&library)
        .arg(manifest.join("../../tools/fixtures/soundd/portaudio.c"))
        .status()?
        .success());

    // A completed legacy process hands off the same settings and alert assets.
    let legacy = || -> Result<Vec<u8>> {
        let output = Command::new("python3")
            .arg("-I")
            .arg(manifest.join("tests/legacy_soundd.py"))
            .arg(params.directory())
            .arg(root)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout.len(), BLOCK);
        Ok(output.stdout)
    };
    let expected = legacy()?;
    let samples = root.join("samples");
    let events = root.join("events");
    let command = |namespace: &str, cycles: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_openpilot-soundd"));
        cmd.arg("--portaudio-library")
            .arg(&library)
            .arg("--assets")
            .arg(root)
            .args(["--cycles", cycles])
            .env_clear()
            .env("OPENPILOT_PREFIX", namespace)
            .env("PARAMS_ROOT", root)
            .env("HOME", root)
            .env("SOUND_FIXTURE_EVENTS", root.join("other.events"))
            .env("SOUND_FIXTURE_SAMPLES", root.join("other.samples"));
        cmd
    };
    for mode in ["failed_start", "inactive", "crash", "restart"] {
        fs::write(&samples, [])?;
        fs::write(&events, [])?;
        prompt(&mut bus)?; // queued while no owner exists, must not play on startup
        let mut owner = Owner(
            command(&prefix, if mode == "crash" { "120" } else { "24" })
                .env("SOUND_FIXTURE_EVENTS", &events)
                .env("SOUND_FIXTURE_SAMPLES", &samples)
                .env(
                    "SOUND_FIXTURE_FAIL_START",
                    if mode == "failed_start" { "1" } else { "0" },
                )
                .env(
                    "SOUND_FIXTURE_INACTIVE",
                    if mode == "inactive" { "1" } else { "0" },
                )
                .stdout(Stdio::null())
                .stderr(Stdio::from(fs::File::create(root.join("stderr"))?))
                .spawn()?,
        );
        let active = matches!(mode, "crash" | "restart");
        if active {
            wait_until(&mut owner, || {
                fs::metadata(&samples).unwrap().len() >= 2 * BLOCK as u64
            })?;
            assert!(
                fs::read(&samples)?.iter().all(|&v| v == 0),
                "{mode}: stale alert"
            );
            if mode == "crash" {
                let duplicate = command(&prefix, "2").output()?;
                assert!(
                    !duplicate.status.success(),
                    "duplicate soundd opened the same output"
                );
                assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already running"));
                assert!(
                    !root.join("other.events").exists(),
                    "duplicate touched PortAudio"
                );
                let other = format!("{prefix}-other");
                let _other_ipc = Directory::new(PathBuf::from(format!("/dev/shm/msgq_{other}")))?;
                assert!(command(&other, "2").output()?.status.success());
                assert!(fs::metadata(root.join("other.samples"))?.len() >= BLOCK as u64);
                assert!(owner.0.try_wait()?.is_none());
            }
            prompt(&mut bus)?;
            wait_until(&mut owner, || {
                fs::read(&samples)
                    .unwrap()
                    .chunks_exact(BLOCK)
                    .any(|b| b == expected)
            })?;
            let before = fs::metadata(&samples)?.len();
            prompt(&mut bus)?;
            wait_until(&mut owner, || {
                fs::metadata(&samples).unwrap().len() >= before + 2 * BLOCK as u64
            })?;
            if mode == "crash" {
                owner.0.kill()?;
            }
        }
        let status = owner.0.wait()?;
        let trace = fs::read_to_string(&events)?;
        let count = |event: &str| trace.matches(&format!("\"event\":\"{event}\"")).count();
        assert_eq!(
            status.success(),
            mode == "restart",
            "{}",
            fs::read_to_string(root.join("stderr"))?
        );
        assert_eq!(count("start"), 1, "{mode}: {trace}");
        if mode != "crash" {
            assert_eq!(count("stop"), 1);
            assert_eq!(count("close"), 1);
        }
        let data = fs::read(&samples)?;
        let audible: Vec<_> = data
            .chunks_exact(BLOCK)
            .filter(|b| b.iter().any(|&v| v != 0))
            .collect();
        assert_eq!(
            audible.len(),
            usize::from(active),
            "{mode}: missing or duplicate alert"
        );
        if active {
            assert!(audible[0] == expected, "{mode}: PCM differs from Python");
        }
        for (key, value) in SETTINGS {
            assert_eq!(fs::read(params.directory().join(key))?, value.as_bytes());
        }
    }
    assert!(legacy()? == expected, "restored Python PCM differs");
    Ok(())
}
