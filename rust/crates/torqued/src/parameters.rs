use crate::{estimator::Estimator, wire, Error};
use openpilot_params::Params;
use std::{
    sync::mpsc,
    thread::{self, JoinHandle},
};

pub fn read(params: &Params, key: &str) -> Result<Option<Vec<u8>>, Error> {
    match params.get(key) {
        Ok(value) => Ok(value.filter(|bytes| !bytes.is_empty())),
        // C++ read_file returns empty on filesystem errors; Cython maps empty bytes to None.
        Err(openpilot_params::Error::Io(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn restore(estimator: &mut Estimator, params: &Params) -> Result<Option<Error>, Error> {
    let previous = read(params, "CarParamsPrevRoute")?;
    let saved = read(params, "LiveTorqueParameters")?;
    let failure = wire::restore(estimator, previous.as_deref(), saved.as_deref())?;
    if failure.is_some() {
        match params.remove("LiveTorqueParameters") {
            Ok(()) | Err(openpilot_params::Error::Io(_)) => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(failure)
}

enum Write {
    Torque(Vec<u8>),
    Finish,
}

pub struct PendingWrites {
    sender: mpsc::Sender<Write>,
    worker: Option<JoinHandle<()>>,
}

impl PendingWrites {
    pub fn new(params: Params) -> Result<Self, Error> {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("torque-params".to_owned())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        Write::Torque(bytes) => {
                            if let Err(error) = params.put("LiveTorqueParameters", &bytes) {
                                eprintln!("torqued: error writing LiveTorqueParameters: {error}");
                            }
                        }
                        Write::Finish => break,
                    }
                }
            })?;
        Ok(Self {
            sender,
            worker: Some(worker),
        })
    }

    pub fn put(&self, bytes: Vec<u8>) -> Result<(), Error> {
        self.sender
            .send(Write::Torque(bytes))
            .map_err(|_| Error::Contract("Params writer stopped"))
    }
}

impl Drop for PendingWrites {
    fn drop(&mut self) {
        // An already stopped writer needs no further signal; otherwise drain queued writes like Params::~Params.
        let _ = self.sender.send(Write::Finish);
        if self
            .worker
            .take()
            .is_some_and(|worker| worker.join().is_err())
        {
            eprintln!("torqued: Params writer panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{read, restore};
    use crate::{
        estimator::{Estimator, Packet, MIN_FILTER_DECAY},
        random::RandomState,
        wire, Error,
    };
    use capnp::{message::Builder, serialize};
    use openpilot_cereal::car_capnp::car_params;
    use openpilot_params::Params;
    use std::fs;

    fn torque_car_bytes() -> Vec<u8> {
        let mut cp = Builder::new_default();
        {
            let mut root = cp.init_root::<car_params::Builder<'_>>();
            root.set_car_fingerprint("test_torque");
            let mut torque = root.init_lateral_tuning().init_torque();
            torque.set_lat_accel_factor(2.5);
            torque.set_friction(0.1);
        }
        serialize::write_message_to_words(&cp)
    }

    fn valid_cache_bytes() -> Result<Vec<u8>, Error> {
        wire::encode(
            &Packet {
                raw: [0.; 3],
                filtered: [2.4, 0.02, 0.11],
                live_valid: true,
                use_params: true,
                points: Some(vec![[0.2, 1., 0.3]]),
                count: 1,
                percent: 0,
                decay: 90.,
                resets: 1.,
            },
            10,
            true,
        )
    }

    #[test]
    fn zero_byte_or_unreadable_prev_route_preserves_valid_torque_cache() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        let cp_bytes = torque_car_bytes();
        let good_cache = valid_cache_bytes()?;
        params.put("CarParamsPrevRoute", b"")?;
        params.put("LiveTorqueParameters", &good_cache)?;

        let mut estimator =
            Estimator::new(wire::car(&cp_bytes)?, (false, false), RandomState::seeded(0));
        assert!(restore(&mut estimator, &params)?.is_none());
        assert_eq!(
            params.get("LiveTorqueParameters")?.as_deref(),
            Some(good_cache.as_slice())
        );
        assert_eq!(estimator.decay, MIN_FILTER_DECAY);

        // Non-NotFound Io error on CarParamsPrevRoute (directory at key path) also falls back
        // to None and preserves LiveTorqueParameters.
        let io_dir = tempfile::tempdir()?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join("CarParamsPrevRoute"))?;
        io_params.put("LiveTorqueParameters", &good_cache)?;
        assert_eq!(read(&io_params, "CarParamsPrevRoute")?, None);
        assert!(restore(&mut estimator, &io_params)?.is_none());
        assert_eq!(
            io_params.get("LiveTorqueParameters")?.as_deref(),
            Some(good_cache.as_slice())
        );

        // Valid CarParamsPrevRoute with corrupt LiveTorqueParameters removes only the cache.
        params.put("CarParamsPrevRoute", &cp_bytes)?;
        params.put("LiveTorqueParameters", b"corrupt-torque")?;
        assert!(restore(&mut estimator, &params)?.is_some());
        assert_eq!(params.get("LiveTorqueParameters")?, None);
        assert_eq!(
            params.get("CarParamsPrevRoute")?.as_deref(),
            Some(cp_bytes.as_slice())
        );
        Ok(())
    }
}
