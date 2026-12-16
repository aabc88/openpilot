use crate::{wire, Error};
use openpilot_logging::{
    producer::Logger,
    record::{Level, Record},
};
use openpilot_params::Params;
use std::{
    sync::mpsc,
    thread::{self, JoinHandle},
};
// Keep the pre-smoothing estimate separate when a user switches back to Python lagd.
const TARGET_DELAY: &str = "LiveDelayRust";

pub fn read(params: &Params, key: &str) -> Result<Option<Vec<u8>>, Error> {
    match params.get(key) {
        Ok(value) => Ok(value.filter(|bytes| !bytes.is_empty())),
        // C++ read_file returns empty on filesystem errors; Cython maps empty bytes to None.
        Err(openpilot_params::Error::Io(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn retrieve(
    params: &Params,
    current: &wire::Car,
    logger: &mut Logger,
) -> Result<Option<(f64, i32)>, Error> {
    let saved = read(params, TARGET_DELAY)?;
    let previous = read(params, "CarParamsPrevRoute")?;
    let Some(bytes) = saved else {
        return Ok(None);
    };
    match wire::saved(&bytes, previous.as_deref().unwrap_or_default(), current) {
        Ok(seed) => Ok(Some(seed)),
        Err(error) => {
            logger.emit(
                openpilot_logging::log_site!(),
                Record::text(
                    Level::Error,
                    format!("Failed to retrieve initial lag: {error}"),
                ),
            )?;
            match params.remove(TARGET_DELAY) {
                // Cython ignores the native remove return code.
                Ok(()) | Err(openpilot_params::Error::Io(_)) => (),
                Err(error) => return Err(error.into()),
            }
            Ok(None)
        }
    }
}
pub struct Writer {
    sender: Option<mpsc::Sender<Vec<u8>>>,
    worker: Option<JoinHandle<()>>,
}
impl Writer {
    pub fn new(params: Params) -> Result<Self, Error> {
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let worker = thread::Builder::new()
            .name("lagd-params".into())
            .spawn(move || {
                for bytes in receiver {
                    if let Err(error) = params.put(TARGET_DELAY, &bytes) {
                        eprintln!("lagd: error writing {TARGET_DELAY}: {error}");
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
        })
    }
    pub fn put(&self, bytes: Vec<u8>) -> Result<(), Error> {
        self.sender
            .as_ref()
            .ok_or(Error::Contract("Params writer closed"))?
            .send(bytes)
            .map_err(|_| Error::Contract("Params writer stopped"))
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.sender.take();
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            eprintln!("lagd: Params writer panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{read, retrieve, TARGET_DELAY};
    use crate::{wire, Error};
    use openpilot_cereal::{
        car_capnp::car_params,
        log_capnp::{event, live_delay_data},
    };
    use openpilot_logging::producer::Factory;
    use openpilot_params::Params;
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Result<Self, Error> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("lagd-{label}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn car_bytes(fingerprint: &str) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        message
            .init_root::<car_params::Builder<'_>>()
            .set_car_fingerprint(fingerprint);
        capnp::serialize::write_message_to_words(&message)
    }

    fn delay_bytes(from_controls_target: bool) -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        let mut root = message.init_root::<event::Builder<'_>>();
        root.set_valid(true);
        let mut delay = root.init_live_delay();
        delay.set_lateral_delay(0.25);
        delay.set_lateral_delay_estimate(0.25);
        delay.set_valid_blocks(5);
        delay.set_status(live_delay_data::Status::Estimated);
        delay.set_from_controls_target(from_controls_target);
        capnp::serialize::write_message_to_words(&message)
    }

    #[test]
    fn legacy_from_controls_target_false_deletes_only_live_delay_rust() -> Result<(), Error> {
        let dir = TempDir::new("legacy")?;
        let params = Params::open(dir.path(), "d")?;
        let previous = car_bytes("test car");
        let current = wire::car(&previous)?;
        let python_delay = b"python-live-delay";
        params.put("CarParamsPrevRoute", &previous)?;
        params.put("LiveDelay", python_delay)?;
        params.put(TARGET_DELAY, &delay_bytes(false))?;

        let mut logger = Factory::new(format!("ipc://{}/l.sock", dir.path().display()))?.logger();
        assert_eq!(retrieve(&params, &current, &mut logger)?, None);
        assert_eq!(params.get(TARGET_DELAY)?, None);
        assert_eq!(
            params.get("LiveDelay")?.as_deref(),
            Some(python_delay.as_slice())
        );
        assert_eq!(
            params.get("CarParamsPrevRoute")?.as_deref(),
            Some(previous.as_slice())
        );
        Ok(())
    }

    #[test]
    fn corrupt_cache_deletes_only_live_delay_rust_and_read_tolerates_io_errors() -> Result<(), Error>
    {
        let dir = TempDir::new("corrupt")?;
        let params = Params::open(dir.path(), "d")?;
        let previous = car_bytes("test car");
        let current = wire::car(&previous)?;
        let python_delay = b"keep-python-delay";
        params.put("CarParamsPrevRoute", &previous)?;
        params.put("LiveDelay", python_delay)?;
        params.put(TARGET_DELAY, b"corrupt-cache")?;

        let mut logger = Factory::new(format!("ipc://{}/l.sock", dir.path().display()))?.logger();
        assert_eq!(retrieve(&params, &current, &mut logger)?, None);
        assert_eq!(params.get(TARGET_DELAY)?, None);
        assert_eq!(
            params.get("LiveDelay")?.as_deref(),
            Some(python_delay.as_slice())
        );
        assert_eq!(
            params.get("CarParamsPrevRoute")?.as_deref(),
            Some(previous.as_slice())
        );

        params.put(TARGET_DELAY, b"")?;
        assert_eq!(read(&params, TARGET_DELAY)?, None);

        let io_dir = TempDir::new("io")?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join(TARGET_DELAY))?;
        assert_eq!(read(&io_params, TARGET_DELAY)?, None);
        Ok(())
    }
}
