//! First-ready physical indicator ownership shared by comma BLE and USB
//! sources. Port of carrot's `tools/jetlink/blink_owner.py`.
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io,
    path::PathBuf,
};

pub const DIRECTORY: &str = "/dev/shm/carrot-bluetooth";
/// Longer than the old receiver's command lease and in-flight send.
pub const GRACE: f64 = 0.9;

fn current(record: &Value, now: f64) -> bool {
    record
        .get("until")
        .and_then(Value::as_f64)
        .is_some_and(|until| until.is_finite() && 0. < until - now && until - now <= GRACE + 1.)
}

fn token() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        let _ = io::Read::read_exact(&mut file, &mut bytes);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub struct Owner {
    name: String,
    directory: PathBuf,
    path: PathBuf,
    temporary: PathBuf,
    lock_path: PathBuf,
    nonblocking_acquire: bool,
    token: String,
    pub held: bool,
    renewed: f64,
}

impl Owner {
    pub fn new(name: &str) -> Self {
        Self::with_options(name, DIRECTORY.into(), false)
    }

    pub fn nonblocking(name: &str) -> Self {
        Self::with_options(name, DIRECTORY.into(), true)
    }

    pub fn with_directory(name: &str, directory: PathBuf) -> Self {
        Self::with_options(name, directory, false)
    }

    pub fn with_options(name: &str, directory: PathBuf, nonblocking_acquire: bool) -> Self {
        let path = directory.join("indicator-owner.json");
        let temporary = path.with_extension("tmp");
        let lock_path = directory.join("indicator-owner.lock");
        Self {
            name: name.to_owned(),
            directory,
            path,
            temporary,
            lock_path,
            nonblocking_acquire,
            token: token(),
            held: false,
            renewed: 0.,
        }
    }

    pub fn acquire(&mut self, ready: bool, now: f64) -> bool {
        if !ready {
            self.release(now);
            return false;
        }
        // A stalled holder must stop before competing again; it cannot
        // resume an old intention after another adapter took ownership.
        if self.held && now - self.renewed >= 0.5 {
            self.release(now);
            return false;
        }
        self.update(false, now).unwrap_or_else(|_| {
            self.held = false;
            false
        })
    }

    /// When the lease was last written.
    pub fn renewed(&self) -> f64 {
        self.renewed
    }

    pub fn release(&mut self, now: f64) {
        if self.held {
            // The last bounded lease expires without a renewal on failure.
            let _ = self.update(true, now);
        }
        self.held = false;
    }

    fn open_lock(&self) -> io::Result<fs::File> {
        let open = || {
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(&self.lock_path)
        };
        match open() {
            Ok(file) => Ok(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(&self.directory)?;
                }
                #[cfg(not(unix))]
                fs::create_dir_all(&self.directory)?;
                open()
            }
            Err(error) => Err(error),
        }
    }

    fn update(&mut self, release: bool, now: f64) -> io::Result<bool> {
        let lock = self.open_lock()?;
        // A busy acquisition/renewal must not block card or grant permission.
        // Explicit release still serializes the full receiver handover grace.
        // Released when `lock` drops.
        let operation = if self.nonblocking_acquire && !release {
            rustix::fs::FlockOperation::NonBlockingLockExclusive
        } else {
            rustix::fs::FlockOperation::LockExclusive
        };
        rustix::fs::flock(&lock, operation)?;
        let record: Value = match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
            Err(error) => return Err(error),
        };
        let ours = record.get("token").and_then(Value::as_str) == Some(self.token.as_str());
        let value = if release {
            if !ours {
                return Ok(false);
            }
            json!({"name": "switching", "token": null, "until": now + GRACE})
        } else {
            if current(&record, now) && !ours {
                self.held = false;
                return Ok(false);
            }
            json!({"name": self.name, "token": self.token, "until": now + GRACE})
        };
        fs::write(&self.temporary, value.to_string())?;
        fs::rename(&self.temporary, &self.path)?;
        self.held = !release;
        self.renewed = now;
        Ok(self.held)
    }
}

#[cfg(test)]
mod tests {
    use super::{Owner, DIRECTORY, GRACE};
    use std::{
        fs::{self, OpenOptions},
        path::PathBuf,
    };

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("blink-owner-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn first_ready_owner_wins_until_release() {
        let dir = std::env::temp_dir().join(format!("blink-owner-{}", std::process::id()));
        let mut ble = Owner::with_directory("S3 BLE", dir.clone());
        let mut usb = Owner::with_directory("USB", dir.clone());
        assert!(ble.acquire(true, 10.));
        assert!(!usb.acquire(true, 10.1), "lease held by BLE");
        assert!(ble.acquire(true, 10.2));
        ble.release(10.3);
        // The switching grace still blocks a different adapter.
        assert!(!usb.acquire(true, 10.4));
        assert!(usb.acquire(true, 11.3));
        // A stalled holder must release before competing again.
        assert!(!usb.acquire(true, 12.));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn busy_kick_renewal_fails_closed_without_overwriting_lease() {
        let default_nb = Owner::nonblocking("CANFD Kick");
        assert!(default_nb.nonblocking_acquire);
        assert_eq!(default_nb.directory, PathBuf::from(DIRECTORY));

        let scratch = Scratch::new("busy");
        let root = scratch.0.join("runtime");
        let mut now = 10.;
        let mut kick = Owner::with_options("CANFD Kick", root.clone(), true);
        let mut peer = Owner::with_directory("USB CAN", root);
        assert!(kick.acquire(true, now));
        let before = fs::read(&kick.path).unwrap();
        {
            let lock = OpenOptions::new()
                .append(true)
                .create(true)
                .open(&kick.lock_path)
                .unwrap();
            rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
            now += 0.05;
            assert!(!kick.acquire(true, now));
            assert!(!kick.held);
            assert_eq!(fs::read(&kick.path).unwrap(), before);
            assert_eq!(kick.renewed(), 10.);
        }
        assert!(!peer.acquire(true, now));
        assert!(kick.acquire(true, now));
        kick.release(now);
        assert!(!peer.acquire(true, now));
        now += GRACE + 0.01;
        assert!(peer.acquire(true, now));
        assert!(!kick.acquire(true, now));
    }
}
