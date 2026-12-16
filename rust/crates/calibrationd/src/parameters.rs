//! Original Params paths, std::stof-compatible reads and off-thread durable writes.
use crate::Error;
use openpilot_params::Params;
use std::{
    sync::mpsc,
    thread::{self, JoinHandle},
};

pub fn open() -> Result<Params, Error> {
    Ok(Params::for_runtime()?)
}

pub fn read(params: &Params, key: &str) -> Result<Option<Vec<u8>>, Error> {
    match params.get(key) {
        Ok(value) => Ok(value.filter(|bytes| !bytes.is_empty())),
        // C++ read_file returns empty on filesystem errors; Cython maps empty bytes to None.
        Err(openpilot_params::Error::Io(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn parse_float(bytes: &[u8]) -> Result<f64, Error> {
    if bytes.is_empty() {
        return Ok(0.0);
    }
    let mut terminated = bytes.to_vec();
    terminated.push(0);
    let start = terminated.as_ptr().cast();
    let mut end = std::ptr::null_mut();
    // SAFETY: the NUL-terminated buffer and writable end pointer outlive strtof; errno is thread-local.
    let (value, error) = unsafe {
        *libc::__errno_location() = 0;
        let value = libc::strtof(start, &mut end);
        (value, *libc::__errno_location())
    };
    if start == end || error == libc::ERANGE {
        return Err(Error::Contract("invalid float parameter"));
    }
    Ok(f64::from(value))
}

pub fn yaw_trim(params: &Params) -> Result<f64, Error> {
    let Some(bytes) = read(params, "CameraYawTrimDeg")? else {
        return Ok(0.0);
    };
    Ok(match parse_float(&bytes) {
        Ok(value) if value.is_finite() => value * 0.01,
        Ok(_) | Err(_) => 0.0,
    })
}

enum Write {
    Calibration(Vec<u8>),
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
            .name("calibration-params".to_owned())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    match command {
                        Write::Calibration(bytes) => {
                            if let Err(error) = params.put("CalibrationParams", &bytes) {
                                eprintln!("calibrationd: error writing CalibrationParams: {error}");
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
            .send(Write::Calibration(bytes))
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
            eprintln!("calibrationd: Params writer panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{read, yaw_trim};
    use crate::Error;
    use openpilot_params::Params;
    use std::fs;

    #[test]
    fn read_tolerates_empty_and_io_errors() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        assert_eq!(read(&params, "CalibrationParams")?, None);

        params.put("CalibrationParams", b"")?;
        assert_eq!(read(&params, "CalibrationParams")?, None);

        params.put("CalibrationParams", b"payload")?;
        assert_eq!(
            read(&params, "CalibrationParams")?.as_deref(),
            Some(b"payload".as_slice())
        );

        let io_dir = tempfile::tempdir()?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join("CalibrationParams"))?;
        assert_eq!(read(&io_params, "CalibrationParams")?, None);

        assert!(matches!(
            read(&params, "NotARealParamsKey"),
            Err(Error::Params(openpilot_params::Error::UnknownKey(_)))
        ));
        Ok(())
    }

    #[test]
    fn yaw_trim_falls_back_to_zero_on_invalid_or_unreadable_values() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let params = Params::open(dir.path(), "d")?;
        assert_eq!(yaw_trim(&params)?, 0.0);

        params.put("CameraYawTrimDeg", b"25")?;
        assert!((yaw_trim(&params)? - 0.25).abs() < 1e-12);
        params.put("CameraYawTrimDeg", b"-15")?;
        assert!((yaw_trim(&params)? - (-0.15)).abs() < 1e-12);

        for invalid in [
            b"".as_slice(),
            b"abc",
            b"not-a-number",
            b"1e9999",
            b"nan",
            b"inf",
            b"-inf",
        ] {
            params.put("CameraYawTrimDeg", invalid)?;
            assert_eq!(yaw_trim(&params)?, 0.0);
        }

        let io_dir = tempfile::tempdir()?;
        let io_params = Params::open(io_dir.path(), "d")?;
        fs::create_dir(io_params.directory().join("CameraYawTrimDeg"))?;
        assert_eq!(yaw_trim(&io_params)?, 0.0);
        Ok(())
    }
}
