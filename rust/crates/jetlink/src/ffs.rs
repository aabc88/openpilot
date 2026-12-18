//! FunctionFS v2 transport, preserving the pinned Jetlink descriptor/chunk contract.
//! Derived from third_party/jetlink/transport/ffs.py, MIT (Zeph Leggett, 2026).
use crate::{
    client::{Message, Transport},
    platform,
    wire::{self, Header},
    Deadline, Error,
};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TrySendError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
const CHUNK: usize = 16 * 1024;
const MAX_MESSAGE: usize = 16 << 20;
pub const EP0_BUSY: &str = "FunctionFS ep0 busy";
/// How long the UDC may sit half-enumerated (`default`/`addressed`) with a host
/// on CC before bouncing UDC (`gadget.py: STALLED_ENUMERATION = 20.0`).
pub const STALLED_ENUMERATION: Duration = Duration::from_secs(20);
const CC_ORIENTATION: &str = "/sys/class/power_supply/usb/typec_cc_orientation";
const REBIND_SETTLE: Duration = Duration::from_millis(500);

pub fn is_ep0_busy(error: &Error) -> bool {
    matches!(error, Error::Contract(EP0_BUSY))
        || matches!(error, Error::Io(io) if io.raw_os_error() == Some(libc::EBUSY))
}

#[derive(Default)]
struct StallWatch {
    stalled_since: Option<Instant>,
    bounced: bool,
}

pub struct Session {
    ep0: Mutex<Option<File>>,
    usb_role: Mutex<()>,
    gadget: PathBuf,
    mount: PathBuf,
    controller: String,
    state: File,
    speed: PathBuf,
    cc_orientation: PathBuf,
    stalled_threshold: Duration,
    rebind_settle: Duration,
    stall: Mutex<StallWatch>,
    stopped: AtomicBool,
    host_ready_until: Mutex<Option<Instant>>,
}
impl Session {
    /// Caller must have exclusively provisioned this gadget.
    pub fn open(mount: &Path, gadget: &Path, udc_root: &Path) -> Result<Arc<Self>, Error> {
        let mut ep0 = OpenOptions::new()
            .read(true)
            .write(true)
            .open(mount.join("ep0"))
            .map_err(|error| {
                if error.raw_os_error() == Some(libc::EBUSY) {
                    Error::Contract(EP0_BUSY)
                } else {
                    error.into()
                }
            })?;
        let descriptor = &mut ep0;
        descriptor.write_all(&wire::descriptors())?;
        descriptor.write_all(&wire::strings())?;
        let mut controllers = fs::read_dir(udc_root)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<Result<Vec<_>, _>>()?;
        controllers.sort();
        let controller = controllers
            .first()
            .ok_or(Error::Contract("no USB controller"))?;
        let controller_name = controller.to_string_lossy().into_owned();
        let state = File::open(udc_root.join(controller).join("state"))?;
        fs::write(gadget.join("UDC"), format!("{controller_name}\n"))?;
        Ok(Arc::new(Self {
            ep0: Mutex::new(Some(ep0)),
            usb_role: Mutex::new(()),
            gadget: gadget.to_owned(),
            mount: mount.to_owned(),
            controller: controller_name,
            state,
            speed: udc_root.join(controller).join("current_speed"),
            cc_orientation: PathBuf::from(CC_ORIENTATION),
            stalled_threshold: STALLED_ENUMERATION,
            rebind_settle: REBIND_SETTLE,
            stall: Mutex::new(StallWatch::default()),
            stopped: AtomicBool::new(false),
            host_ready_until: Mutex::new(None),
        }))
    }
    pub fn speed(&self) -> Result<String, Error> {
        Ok(fs::read_to_string(&self.speed)?.trim().to_owned())
    }
    pub fn bound(&self) -> Result<bool, Error> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(false);
        }
        let _role = self
            .usb_role
            .lock()
            .map_err(|_| Error::Contract("USB role mutex poisoned"))?;
        Ok(!self.stopped.load(Ordering::Acquire)
            && !fs::read_to_string(self.gadget.join("UDC"))?
                .trim()
                .is_empty())
    }
    pub fn udc_state(&self) -> Result<String, Error> {
        let mut buffer = [0; 64];
        let n = self.state.read_at(&mut buffer, 0)?;
        Ok(String::from_utf8_lossy(buffer[..n].trim_ascii()).into_owned())
    }
    pub fn configured(&self) -> Result<bool, Error> {
        Ok(self.udc_state()? == "configured")
    }
    pub fn port_has_host(&self) -> bool {
        fs::read_to_string(&self.cc_orientation)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .is_some_and(|v| v != 0)
    }
    pub fn rebind(&self) -> Result<(), Error> {
        let _role = self
            .usb_role
            .lock()
            .map_err(|_| Error::Contract("USB role mutex poisoned"))?;
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        unbind(&self.gadget)?;
        if !self.rebind_settle.is_zero() {
            thread::sleep(self.rebind_settle);
        }
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        fs::write(self.gadget.join("UDC"), format!("{}\n", self.controller))?;
        Ok(())
    }
    /// Detects a half-enumerated bus (`default`/`addressed` for >20 s while
    /// `typec_cc_orientation` shows a host) and bounces UDC once per attach.
    pub fn check_stalled_enumeration(&self) -> Result<bool, Error> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(false);
        }
        let state = self.udc_state()?;
        let has_host = self.port_has_host();
        let stalled = matches!(state.as_str(), "default" | "addressed") && has_host;
        let should_bounce = {
            let mut watch = self
                .stall
                .lock()
                .map_err(|_| Error::Contract("stall watch poisoned"))?;
            if state == "configured" || !has_host {
                watch.stalled_since = None;
                watch.bounced = false;
                false
            } else if !stalled {
                watch.stalled_since = None;
                false
            } else {
                let since = *watch.stalled_since.get_or_insert_with(Instant::now);
                if !watch.bounced && since.elapsed() > self.stalled_threshold {
                    watch.bounced = true;
                    true
                } else {
                    false
                }
            }
        };
        if should_bounce {
            eprintln!(
                "jetlink: USB bus half-enumerated ({state}) for >{}s, bouncing UDC",
                self.stalled_threshold.as_secs()
            );
            self.rebind()?;
            return Ok(true);
        }
        Ok(false)
    }
    fn wait_configured(&self, deadline: Deadline) -> Result<(), Error> {
        while !self.configured()? {
            if self.stopped.load(Ordering::Acquire) {
                return Err(Error::Closed);
            }
            if let Err(error) = self.check_stalled_enumeration() {
                eprintln!("jetlink stalled enumeration bounce: {error}");
            }
            deadline.remaining()?;
            thread::park_timeout(Duration::from_millis(20));
        }
        Ok(())
    }
    fn retry_host_claim(&self) -> Result<bool, Error> {
        if self.stopped.load(Ordering::Acquire) || !self.configured()? {
            return Ok(false);
        }
        let mut until = self
            .host_ready_until
            .lock()
            .map_err(|_| Error::Contract("host readiness poisoned"))?;
        let deadline = *until.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
        if Instant::now() >= deadline {
            return Ok(false);
        }
        drop(until);
        thread::park_timeout(Duration::from_millis(5));
        Ok(true)
    }
    /// Unbinds UDC and marks the session stopped while keeping `ep0` open so
    /// in-flight `ep1`/`ep2` endpoint I/O completes with ESHUTDOWN and closes
    /// before `ep0` is released (`jetlink/transport/ffs.py:395-400`).
    pub fn begin_teardown(&self) -> Result<(), Error> {
        self.stopped.store(true, Ordering::Release);
        let _role = self
            .usb_role
            .lock()
            .map_err(|_| Error::Contract("USB role mutex poisoned"))?;
        unbind(&self.gadget)
    }
    /// Releases `ep0` after all endpoint files (`ep1`/`ep2`) have been closed.
    pub fn finish_teardown(&self) -> Result<(), Error> {
        let _role = self
            .usb_role
            .lock()
            .map_err(|_| Error::Contract("USB role mutex poisoned"))?;
        self.ep0
            .lock()
            .map_err(|_| Error::Contract("ep0 mutex poisoned"))?
            .take();
        Ok(())
    }
    pub fn teardown(&self) -> Result<(), Error> {
        self.begin_teardown()?;
        self.finish_teardown()
    }
    fn abort_write(&self) -> Result<(), Error> {
        let _role = self
            .usb_role
            .lock()
            .map_err(|_| Error::Contract("USB role mutex poisoned"))?;
        if self.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        unbind(&self.gadget)
    }
}

/// Detaches the gadget from its controller. A gadget that is already detached
/// answers ENODEV; that is the state asked for, not a failure. Treating it as
/// one ended the daemon after every lost session, so the manager restarted it
/// and the phone saw the cable drop and return in a loop.
fn unbind(gadget: &Path) -> Result<(), Error> {
    match fs::write(gadget.join("UDC"), b"\n") {
        Err(error) if error.raw_os_error() == Some(libc::ENODEV) => Ok(()),
        result => Ok(result?),
    }
}

struct Watch {
    deadline: Mutex<Option<Deadline>>,
    aborted: AtomicBool,
    stopped: AtomicBool,
}
pub struct FfsTransport {
    version: wire::Version,
    session: Arc<Session>,
    writer: Option<File>,
    chunks: Option<Receiver<Result<Vec<u8>, Error>>>,
    free: Arc<Mutex<Vec<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    watch: Arc<Watch>,
    receive: VecDeque<u8>,
}
impl FfsTransport {
    pub fn new(session: Arc<Session>) -> Self {
        Self {
            session,
            version: wire::Version::V2,
            writer: None,
            chunks: None,
            free: Arc::new(Mutex::new(Vec::new())),
            stop: Arc::new(AtomicBool::new(false)),
            watch: Arc::new(Watch {
                deadline: Mutex::new(None),
                aborted: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
            }),
            receive: VecDeque::with_capacity(256 << 10),
        }
    }
    pub fn with_version(session: Arc<Session>, version: wire::Version) -> Self {
        let mut transport = Self::new(session);
        transport.version = version;
        transport
    }
    fn endpoints(&mut self, deadline: Deadline) -> Result<(), Error> {
        if self.writer.is_some() {
            return Ok(());
        }
        let bound = Deadline::after(Duration::from_secs(10))?;
        self.session
            .wait_configured(Deadline(bound.0.min(deadline.0)))?;
        let reader = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.session.mount.join("ep1"))?;
        let writer = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.session.mount.join("ep2"))?;
        let (tx, rx) = mpsc::sync_channel(512);
        let stop = Arc::clone(&self.stop);
        let session = Arc::clone(&self.session);
        let free = Arc::clone(&self.free);
        thread::Builder::new()
            .name("jetlink-ffs-read".into())
            .spawn(move || {
                let result = read_loop(reader, &session, &stop, &free, &tx);
                if let Err(error) = result {
                    if tx.send(Err(error)).is_err() {
                        eprintln!("jetlink reader receiver closed");
                    }
                }
            })?;
        let watch = Arc::clone(&self.watch);
        let session = Arc::clone(&self.session);
        thread::Builder::new()
            .name("jetlink-ffs-watch".into())
            .spawn(move || {
                platform::background();
                while !watch.stopped.load(Ordering::Acquire) {
                    let expired = match watch.deadline.lock() {
                        Ok(value) => value.is_some_and(|deadline| deadline.remaining().is_err()),
                        Err(_) => true,
                    };
                    if expired {
                        watch.aborted.store(true, Ordering::Release);
                        if let Err(error) = session.abort_write() {
                            eprintln!("jetlink write watchdog: {error}");
                        }
                        break;
                    }
                    thread::park_timeout(Duration::from_millis(2));
                }
            })?;
        self.writer = Some(writer);
        self.chunks = Some(rx);
        Ok(())
    }
    fn fill(&mut self, count: usize, deadline: Deadline) -> Result<(), Error> {
        while self.receive.len() < count {
            let mut chunk = self
                .chunks
                .as_ref()
                .ok_or(Error::Closed)?
                .recv_timeout(deadline.remaining()?)
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => Error::Deadline,
                    mpsc::RecvTimeoutError::Disconnected => Error::Closed,
                })??;
            self.receive.extend(chunk.iter().copied());
            chunk.clear();
            let mut free = self
                .free
                .lock()
                .map_err(|_| Error::Contract("reader buffers poisoned"))?;
            if free.len() < 16 {
                free.push(chunk);
            }
        }
        Ok(())
    }
}
fn read_loop(
    mut reader: File,
    session: &Session,
    stop: &AtomicBool,
    free: &Mutex<Vec<Vec<u8>>>,
    tx: &mpsc::SyncSender<Result<Vec<u8>, Error>>,
) -> Result<(), Error> {
    let _mask = platform::SignalMask::block_all()?;
    platform::background();
    if let Err(error) = platform::scheduler(Some(51)) {
        eprintln!("jetlink reader priority: {error}");
    }
    {
        let mut pool = free
            .lock()
            .map_err(|_| Error::Contract("reader buffers poisoned"))?;
        for _ in 0..16 {
            pool.push(Vec::with_capacity(CHUNK));
        }
    }
    while !stop.load(Ordering::Acquire) && !session.stopped.load(Ordering::Acquire) {
        if !session.configured()? {
            return Err(Error::Contract("host disconnected"));
        }
        let mut buffer = free
            .lock()
            .map_err(|_| Error::Contract("reader buffers poisoned"))?
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(CHUNK));
        buffer.resize(CHUNK, 0);
        let size = match reader.read(&mut buffer) {
            Ok(size) => size,
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EIO | libc::ESHUTDOWN | libc::ENODEV)
                ) && session.retry_host_claim()? =>
            {
                continue
            }
            Err(error) => return Err(error.into()),
        };
        if size == 0 {
            return Err(Error::Closed);
        }
        buffer.truncate(size);
        let mut item = Ok(buffer);
        loop {
            match tx.try_send(item) {
                Ok(()) => break,
                Err(TrySendError::Full(returned)) => {
                    item = returned;
                    if stop.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    thread::park_timeout(Duration::from_millis(2));
                }
                Err(TrySendError::Disconnected(_)) => return Ok(()),
            }
        }
    }
    Ok(())
}
impl Transport for FfsTransport {
    fn version(&self) -> wire::Version {
        self.version
    }
    fn send(&mut self, mut bytes: &[u8], deadline: Deadline) -> Result<(), Error> {
        self.endpoints(deadline)?;
        if self.watch.aborted.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let _mask = platform::SignalMask::block_all()?;
        *self
            .watch
            .deadline
            .lock()
            .map_err(|_| Error::Contract("watchdog poisoned"))? = Some(deadline);
        let result = (|| {
            let mut quantum = 512 * 1024;
            while !bytes.is_empty() {
                deadline.remaining()?;
                let n = match self
                    .writer
                    .as_mut()
                    .ok_or(Error::Closed)?
                    .write(&bytes[..bytes.len().min(quantum)])
                {
                    Ok(0) => return Err(Error::Closed),
                    Ok(n) => n,
                    Err(error) if error.raw_os_error() == Some(libc::ENOMEM) && quantum > CHUNK => {
                        quantum = (quantum / 2).max(CHUNK);
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                bytes = &bytes[n..];
            }
            deadline.remaining()?;
            Ok(())
        })();
        *self
            .watch
            .deadline
            .lock()
            .map_err(|_| Error::Contract("watchdog poisoned"))? = None;
        if self.watch.aborted.load(Ordering::Acquire) {
            return Err(Error::Deadline);
        }
        result
    }
    fn receive(&mut self, deadline: Deadline) -> Result<Message, Error> {
        self.endpoints(deadline)?;
        self.fill(32, deadline)?;
        let mut bytes = [0; 32];
        for (target, source) in bytes.iter_mut().zip(self.receive.iter()) {
            *target = *source;
        }
        let header = Header::decode_version(&bytes, self.version)?;
        let length = usize::try_from(header.length).map_err(|_| Error::Contract("wire length"))?;
        if length > MAX_MESSAGE {
            return Err(Error::Contract("wire message cap"));
        }
        let pad = usize::from(header.flags & wire::PADDED != 0);
        self.fill(32 + length + pad, deadline)?;
        self.receive.drain(..32);
        let payload = self.receive.drain(..length).collect();
        self.receive.drain(..pad);
        deadline.remaining()?;
        Ok(Message { header, payload })
    }
    fn close(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.watch.stopped.store(true, Ordering::Release);
        if !self.session.stopped.load(Ordering::Acquire) {
            if let Err(error) = self.session.teardown() {
                eprintln!("jetlink transport close: {error}");
            }
        }
    }
}
impl Drop for FfsTransport {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session(
        dir: &Path,
        state_text: &str,
        cc_text: &str,
        threshold: Duration,
    ) -> Arc<Session> {
        let mount = dir.join("ffs");
        let gadget = dir.join("gadget");
        let udc = dir.join("udc/a600000.dwc3");
        let cc = dir.join("typec_cc_orientation");
        fs::create_dir_all(&mount).unwrap();
        fs::create_dir_all(&gadget).unwrap();
        fs::create_dir_all(&udc).unwrap();
        fs::write(mount.join("ep0"), b"").unwrap();
        fs::write(udc.join("state"), state_text).unwrap();
        fs::write(udc.join("current_speed"), "super-speed\n").unwrap();
        fs::write(&cc, cc_text).unwrap();
        let mut session = Arc::try_unwrap(
            Session::open(&mount, &gadget, &dir.join("udc")).unwrap(),
        )
        .ok()
        .unwrap();
        session.cc_orientation = cc;
        session.stalled_threshold = threshold;
        session.rebind_settle = Duration::ZERO;
        Arc::new(session)
    }

    #[test]
    fn stalled_enumeration_bounces_udc_once_when_host_present_on_cc() {
        let dir = tempfile::tempdir().unwrap();
        let session = test_session(
            dir.path(),
            "default\n",
            "1\n",
            Duration::from_millis(15),
        );
        // Before threshold expires, no bounce occurs.
        assert!(!session.check_stalled_enumeration().unwrap());
        thread::sleep(Duration::from_millis(25));
        // Overwrite UDC marker to verify rebind writes the controller back.
        fs::write(dir.path().join("gadget/UDC"), "stale\n").unwrap();
        assert!(session.check_stalled_enumeration().unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("gadget/UDC")).unwrap(),
            "a600000.dwc3\n"
        );
        // Does not bounce a second time on the same plug even if still stalled.
        thread::sleep(Duration::from_millis(25));
        assert!(!session.check_stalled_enumeration().unwrap());
        // Physical unplug (`cc_orientation == 0`) resets the bounce latch.
        fs::write(dir.path().join("typec_cc_orientation"), "0\n").unwrap();
        assert!(!session.check_stalled_enumeration().unwrap());
        fs::write(dir.path().join("typec_cc_orientation"), "2\n").unwrap();
        fs::write(dir.path().join("udc/a600000.dwc3/state"), "addressed\n").unwrap();
        assert!(!session.check_stalled_enumeration().unwrap());
        thread::sleep(Duration::from_millis(25));
        assert!(session.check_stalled_enumeration().unwrap());
    }

    #[test]
    fn stalled_enumeration_does_not_bounce_without_host_or_when_not_attached() {
        let dir = tempfile::tempdir().unwrap();
        let session = test_session(
            dir.path(),
            "default\n",
            "0\n",
            Duration::from_millis(10),
        );
        assert!(!session.check_stalled_enumeration().unwrap());
        thread::sleep(Duration::from_millis(20));
        assert!(!session.check_stalled_enumeration().unwrap());

        fs::write(dir.path().join("typec_cc_orientation"), "1\n").unwrap();
        fs::write(dir.path().join("udc/a600000.dwc3/state"), "not attached\n").unwrap();
        assert!(!session.check_stalled_enumeration().unwrap());
        thread::sleep(Duration::from_millis(20));
        assert!(!session.check_stalled_enumeration().unwrap());
    }

    #[test]
    fn is_ep0_busy_detects_contract_and_ebusy_io_errors() {
        assert!(is_ep0_busy(&Error::Contract(EP0_BUSY)));
        assert!(is_ep0_busy(&Error::Io(std::io::Error::from_raw_os_error(
            libc::EBUSY
        ))));
        assert!(!is_ep0_busy(&Error::Io(std::io::Error::from_raw_os_error(
            libc::ENODEV
        ))));
        assert!(!is_ep0_busy(&Error::Closed));
    }

    #[test]
    fn bound_waits_across_rebind_and_stays_true() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("ffs");
        let gadget = dir.path().join("gadget");
        let udc = dir.path().join("udc/a600000.dwc3");
        fs::create_dir_all(&mount).unwrap();
        fs::create_dir_all(&gadget).unwrap();
        fs::create_dir_all(&udc).unwrap();
        fs::write(mount.join("ep0"), b"").unwrap();
        fs::write(udc.join("state"), "default\n").unwrap();
        fs::write(udc.join("current_speed"), "super-speed\n").unwrap();
        let mut session = Arc::try_unwrap(
            Session::open(&mount, &gadget, &dir.path().join("udc")).unwrap(),
        )
        .ok()
        .unwrap();
        session.rebind_settle = Duration::from_millis(60);
        let session = Arc::new(session);

        let rebinder = Arc::clone(&session);
        let handle = thread::spawn(move || rebinder.rebind().unwrap());
        thread::sleep(Duration::from_millis(15));
        assert!(
            session.bound().unwrap(),
            "bound() must not transiently report false while rebind() holds usb_role"
        );
        handle.join().unwrap();
        assert!(session.bound().unwrap());

        session.teardown().unwrap();
        assert!(!session.bound().unwrap());
    }

    #[test]
    fn begin_teardown_unbinds_udc_before_finish_teardown_closes_ep0() {
        let dir = tempfile::tempdir().unwrap();
        let session = test_session(
            dir.path(),
            "configured\n",
            "1\n",
            Duration::from_millis(20),
        );
        assert!(session.bound().unwrap());
        assert!(session.ep0.lock().unwrap().is_some());

        session.begin_teardown().unwrap();
        assert!(!session.bound().unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("gadget/UDC")).unwrap().trim(),
            ""
        );
        assert!(
            session.ep0.lock().unwrap().is_some(),
            "ep0 must remain open until endpoint workers finish closing ep1/ep2"
        );

        session.finish_teardown().unwrap();
        assert!(session.ep0.lock().unwrap().is_none());
    }
}
