use crate::{
    clear_locks,
    http::{HttpTransfer, SigningKey},
    Backoff, Error, Event, EventSink, Uploader, XattrCache,
};
use openpilot_cereal::log_capnp::event;
use openpilot_logging::{
    log_site,
    producer::{Factory, Logger},
    record::Level,
    site::Site,
};
use openpilot_messaging::{runtime::SubMaster, state::Options};
use openpilot_params::Params;
use rand::Rng;
use std::{
    env,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub struct RuntimeEvents(Logger);
impl RuntimeEvents {
    pub fn new(logger: Logger) -> Self {
        Self(logger)
    }
    fn info(&mut self, site: Site, text: String) -> Result<(), openpilot_logging::Error> {
        self.emit(Event::text(site, Level::Info, text))
    }
}
impl EventSink for RuntimeEvents {
    fn emit(&mut self, event: Event) -> Result<(), openpilot_logging::Error> {
        let (site, record) = event.into_record()?;
        self.0.emit(site, record)?;
        Ok(())
    }
}
pub fn persist_root() -> Result<PathBuf, Error> {
    if Path::new("/TICI").is_file() {
        return Ok("/persist".into());
    }
    let mut name = std::ffi::OsString::from(".comma");
    name.push(env::var_os("OPENPILOT_PREFIX").unwrap_or_default());
    Ok(home::home_dir()
        .ok_or(Error::Configuration("home directory unavailable"))?
        .join(name)
        .join("persist"))
}
fn sleep(stop: &AtomicBool, seconds: f64) {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    while !stop.load(Ordering::Relaxed) {
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}
const VERSION_HEADER_REL: &str = "openpilot/common/version.h";

fn check_connect_enabled(enabled: bool, events: &mut impl EventSink) -> Result<bool, Error> {
    if enabled {
        return Ok(true);
    }
    events.emit(Event::text(
        log_site!(),
        Level::Info,
        "comma Connect is disabled; uploader exiting".into(),
    ))?;
    Ok(false)
}

fn uploader_cpu_set() -> rustix::thread::CpuSet {
    let mut cpus = rustix::thread::CpuSet::new();
    for cpu in 0..3 {
        cpus.set(cpu);
    }
    cpus
}

pub fn version_header() -> PathBuf {
    let env_roots = ["BASEDIR", "OPENPILOT_BASEDIR", "OPENPILOT_ROOT"]
        .into_iter()
        .filter_map(env::var_os)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let exe = env::current_exe().ok();
    let cwd = env::current_dir().ok();
    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    resolve_version_header(
        &env_roots,
        exe.as_deref(),
        cwd.as_deref(),
        Some(&manifest_root),
    )
}

fn resolve_version_header(
    env_roots: &[PathBuf],
    current_exe: Option<&Path>,
    current_dir: Option<&Path>,
    manifest_root: Option<&Path>,
) -> PathBuf {
    for root in env_roots {
        let candidate = root.join(VERSION_HEADER_REL);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Some(parent) = current_exe.and_then(Path::parent) {
        for ancestor in parent.ancestors() {
            let candidate = ancestor.join(VERSION_HEADER_REL);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(cwd) = current_dir {
        for ancestor in cwd.ancestors() {
            let candidate = ancestor.join(VERSION_HEADER_REL);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    if let Some(root) = manifest_root {
        let candidate = root.join(VERSION_HEADER_REL);
        if candidate.is_file() {
            return candidate;
        }
    }
    env_roots
        .first()
        .map(|root| root.join(VERSION_HEADER_REL))
        .or_else(|| current_dir.map(|cwd| cwd.join(VERSION_HEADER_REL)))
        .unwrap_or_else(|| PathBuf::from(VERSION_HEADER_REL))
}

pub fn run(cycles: Option<u64>) -> Result<(), Error> {
    if !crate::comma_connect_enabled() {
        if let Ok(factory) = Factory::for_runtime() {
            let mut events = RuntimeEvents(factory.logger());
            let _ = check_connect_enabled(false, &mut events);
        }
        return Ok(());
    }
    let allow_sleep = env::var("UPLOADER_SLEEP")
        .unwrap_or_else(|_| "1".into())
        .trim()
        .parse::<i128>()
        .map_err(|_| Error::Configuration("UPLOADER_SLEEP must be an integer"))?
        != 0;
    let force_wifi = env::var_os("FORCEWIFI").is_some();
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    let mut events = RuntimeEvents(Factory::for_runtime()?.logger());
    let cpus = uploader_cpu_set();
    if let Err(error) = rustix::thread::sched_setaffinity(None, &cpus) {
        events.emit(Event::exception(
            log_site!(),
            "failed to set core affinity",
            &error,
        ))?;
    }
    let root = openpilot_deleter::platform::log_root()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    clear_locks(&root, &mut events)?;
    let params = Params::for_runtime()?;
    let Some(dongle_id) = openpilot_params_typed::get_string(&params, "DongleId", &mut events.0)?
    else {
        events.info(log_site!(), "uploader missing dongle_id".into())?;
        return Err(Error::Configuration(
            "uploader can't start without dongle id",
        ));
    };
    let mut subscriptions = SubMaster::for_runtime(&["deviceState"], Options::default())?;
    let transfer = HttpTransfer {
        api_host: env::var("API_HOST").unwrap_or_else(|_| "https://api.commadotai.com".into()),
        dongle_id,
        key: SigningKey::load(&persist_root()?)?,
        version_header: version_header(),
        fake_upload: env::var_os("FAKEUPLOAD").is_some(),
        socket_timeout: Duration::from_secs(10),
    };
    let mut uploader = Uploader::new(root, transfer, XattrCache::default(), events);
    let mut backoff = Backoff::default();
    let mut remaining = cycles;
    while !stop.load(Ordering::Relaxed) {
        subscriptions.update(Duration::ZERO)?;
        let offroad = params.get_bool("IsOffroad")?;
        let event::Which::DeviceState(device) = subscriptions
            .state
            .topic("deviceState")?
            .event()?
            .which()
            .map_err(|_| Error::Configuration("invalid deviceState event"))?
        else {
            return Err(Error::Configuration("invalid deviceState event"));
        };
        let device = device?;
        let network_type = device
            .get_network_type()
            .map_or_else(|error| error.0, |value| value as u16);
        let delay = if network_type == 0 && !force_wifi {
            if offroad {
                60.0
            } else {
                5.0
            }
        } else {
            let requested = openpilot_params_typed::get_string(
                &params,
                "AthenadRecentlyViewedRoutes",
                &mut uploader.events.0,
            )?;
            let outcome = uploader.step(
                network_type,
                device.get_network_metered(),
                requested.as_deref(),
            )?;
            if outcome == crate::Outcome::Failure {
                uploader
                    .events
                    .info(log_site!(), format!("upload backoff {}", backoff.current()))?;
            }
            backoff.next(outcome, offroad, rand::rng().random())
        };
        if let Some(count) = &mut remaining {
            *count -= 1;
            if *count == 0 {
                break;
            }
        }
        if allow_sleep {
            sleep(&stop, delay);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, fs};

    struct EnvGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvGuard {
        fn new(key: &'static str) -> Self {
            let previous = env::var_os(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => env::set_var(self.key, value),
                None => env::remove_var(self.key),
            }
        }
    }

    fn write_version_header(root: &Path, version: &str) -> PathBuf {
        let path = root.join(VERSION_HEADER_REL);
        fs::create_dir_all(path.parent().expect("version.h parent")).expect("create parent dirs");
        fs::write(&path, format!("#define COMMA_VERSION \"{version}\"\n")).expect("write version.h");
        path
    }

    #[test]
    fn comma_connect_enabled_requires_exact_one() {
        assert!(!crate::comma_connect_enabled_value(None));
        for disabled in ["", "0", "false", "true", "1 ", " 1", "yes"] {
            assert!(
                !crate::comma_connect_enabled_value(Some(disabled)),
                "expected disabled for {disabled:?}"
            );
        }
        assert!(crate::comma_connect_enabled_value(Some("1")));

        let mut events = Vec::new();
        assert!(!check_connect_enabled(false, &mut events).expect("disabled check"));
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            Event::Text {
                level: Level::Info,
                message,
                ..
            } if message.contains("disabled")
        ));

        events.clear();
        assert!(check_connect_enabled(true, &mut events).expect("enabled check"));
        assert!(events.is_empty());
    }

    #[test]
    fn run_returns_ok_immediately_when_comma_connect_disabled() {
        let _lock = crate::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _guard = EnvGuard::new("COMMA_CONNECT_ENABLED");

        env::remove_var("COMMA_CONNECT_ENABLED");
        run(Some(1)).expect("unset COMMA_CONNECT_ENABLED exits cleanly");

        env::set_var("COMMA_CONNECT_ENABLED", "0");
        run(Some(1)).expect("COMMA_CONNECT_ENABLED=0 exits cleanly");
    }

    #[test]
    fn uploader_cpu_affinity_restricts_to_cores_0_to_2() {
        let cpus = uploader_cpu_set();
        let enabled: Vec<usize> = (0..rustix::thread::CpuSet::MAX_CPU)
            .filter(|&cpu| cpus.is_set(cpu))
            .collect();
        assert_eq!(enabled, vec![0, 1, 2]);
        assert!(!cpus.is_set(3));
    }

    #[test]
    fn resolve_version_header_prefers_basedir_then_exe_cwd_and_manifest() {
        let env_dir = tempfile::tempdir().expect("env tempdir");
        let exe_dir = tempfile::tempdir().expect("exe tempdir");
        let cwd_dir = tempfile::tempdir().expect("cwd tempdir");
        let manifest_dir = tempfile::tempdir().expect("manifest tempdir");
        let empty_dir = tempfile::tempdir().expect("empty tempdir");

        let env_header = write_version_header(env_dir.path(), "env-ver");
        let exe_header = write_version_header(exe_dir.path(), "exe-ver");
        let cwd_header = write_version_header(cwd_dir.path(), "cwd-ver");
        let manifest_header = write_version_header(manifest_dir.path(), "manifest-ver");

        let exe_bin = exe_dir.path().join("rust/bin/openpilot-uploader");
        let nested_cwd = cwd_dir.path().join("rust/crates/uploader");
        let empty_exe = empty_dir.path().join("bin/openpilot-uploader");

        // 1) BASEDIR/env root wins even when cwd/exe point elsewhere.
        assert_eq!(
            resolve_version_header(
                &[env_dir.path().to_path_buf()],
                Some(&exe_bin),
                Some(&nested_cwd),
                Some(manifest_dir.path()),
            ),
            env_header
        );

        // 2) Executable ancestor wins when no env root exists, regardless of cwd.
        assert_eq!(
            resolve_version_header(
                &[],
                Some(&exe_bin),
                Some(empty_dir.path()),
                Some(manifest_dir.path()),
            ),
            exe_header
        );

        // 3) Working directory ancestor wins when env and exe do not contain version.h.
        assert_eq!(
            resolve_version_header(
                &[],
                Some(&empty_exe),
                Some(&nested_cwd),
                Some(manifest_dir.path()),
            ),
            cwd_header
        );

        // 4) Compile-time manifest root fallback when env, exe, and cwd lack version.h.
        assert_eq!(
            resolve_version_header(
                &[],
                Some(&empty_exe),
                Some(empty_dir.path()),
                Some(manifest_dir.path()),
            ),
            manifest_header
        );

        // 5) Missing everywhere falls back to explicit env root path before cwd.
        assert_eq!(
            resolve_version_header(
                &[empty_dir.path().to_path_buf()],
                Some(&empty_exe),
                Some(empty_dir.path()),
                Some(empty_dir.path()),
            ),
            empty_dir.path().join(VERSION_HEADER_REL)
        );

        // 6) Runtime version_header() honors BASEDIR env var.
        let _lock = crate::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _g1 = EnvGuard::new("BASEDIR");
        let _g2 = EnvGuard::new("OPENPILOT_BASEDIR");
        let _g3 = EnvGuard::new("OPENPILOT_ROOT");
        env::set_var("BASEDIR", env_dir.path());
        env::remove_var("OPENPILOT_BASEDIR");
        env::remove_var("OPENPILOT_ROOT");
        assert_eq!(version_header(), env_header);
    }
}
