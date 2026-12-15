//! Trust is persistent. An authorization to send is never persistent.
//! Only the owner of the currently idle USB session can consume a request.
use super::provision::Offer;
use openpilot_params::Params;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

const KEY: &str = "SsikssikJetlinkWifi";
const CONFIRM: Duration = Duration::from_secs(60);
// The server discards its challenge after 15 seconds, including offer creation.
const WINDOW: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    View,
    Find,
    Trust,
    Sync,
    Stop,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub action: Action,
    pub peer: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Off,
    Search,
    Confirm,
    Paired,
    Sent,
    Missing,
    Unsupported,
    Different,
    Upgrade,
    Failed,
    Busy,
    Disconnected,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub enabled: bool,
    pub editable: bool,
    pub state: Stage,
    pub trusted: bool,
    pub peer: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum Fault {
    Invalid,
    Denied,
    Conflict,
    Expired,
    Unavailable,
}

fn valid_peer(peer: &str) -> bool {
    peer.len() == 64
        && peer
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    // Deliberately not Python's {peer: ...}, which can sync on a later wake.
    rust_peer: String,
}

fn pin(p: &Params) -> Option<String> {
    let data = fs::read(p.directory().join(KEY)).ok()?;
    let pin: Pin = serde_json::from_slice(&data).ok()?;
    valid_peer(&pin.rust_peer).then_some(pin.rust_peer)
}

type Connected = Arc<dyn Fn() -> bool + Send + Sync>;
// Bind the requested operation and its pin at the moment of approval.
// Re-reading a newly saved pin must never promote discovery into a send.
enum Intent {
    Find,
    Sync(String),
}

struct State {
    connected: Option<Connected>,
    idle_since: u64,
    stage: Stage,
    candidate: Option<String>,
    deadline: Option<Instant>,
    generation: u64,
    queued: Option<Intent>,
}

impl State {
    fn reset(&mut self, stage: Stage) {
        self.generation = self.generation.wrapping_add(1);
        self.candidate = None;
        self.deadline = None;
        self.queued = None;
        self.stage = stage;
    }
}

pub(super) struct Shared {
    params: Params,
    state: Mutex<State>,
    wake: AtomicBool,
}

impl Shared {
    pub(super) fn new(params: Params) -> Self {
        Self {
            params,
            state: Mutex::new(State {
                connected: None,
                idle_since: 0,
                stage: Stage::Off,
                candidate: None,
                deadline: None,
                generation: 0,
                queued: None,
            }),
            wake: AtomicBool::new(false),
        }
    }

    fn gates(&self, state: &State) -> (bool, bool, bool) {
        // Do not use a cached offroad value at a disclosure boundary.
        let flag = |key: &str, value: &[u8]| {
            fs::read(self.params.directory().join(key)).is_ok_and(|v| v == value)
        };
        let enabled = flag(openpilot_ssikssik::USB, b"1");
        let connected = state.connected.as_ref().is_some_and(|check| check());
        let parked = crate::park::in_park() || (flag("IsOffroad", b"1") && flag("IsOnroad", b"0"));
        (enabled, connected, enabled && parked)
    }

    pub(super) fn check_window(&self) {
        if let Ok(mut s) = self.state.lock() {
            if s.deadline.is_some_and(|end| Instant::now() < end)
                && !matches!(self.gates(&s), (true, true, true))
            {
                s.reset(Stage::Off);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn request(&self, request: Request) -> Result<View, Fault> {
        self.dispatch(request, crate::now_ns())
    }

    pub(super) fn dispatch(&self, request: Request, issued_ns: u64) -> Result<View, Fault> {
        use Action::*;
        if request.peer.as_deref().is_some_and(|p| !valid_peer(p)) {
            return Err(Fault::Invalid);
        }
        let mut s = self.state.lock().map_err(|_| Fault::Unavailable)?;
        let (enabled, connected, permitted) = self.gates(&s);
        let mut trusted = pin(&self.params);
        let expired = s.deadline.is_some_and(|end| Instant::now() >= end);
        if expired || !permitted || !connected {
            s.reset(Stage::Off);
        }
        if s.stage == Stage::Confirm && trusted.is_some() {
            s.reset(Stage::Off);
        }
        let peer = trusted.as_ref().or(s.candidate.as_ref());
        if request.action != View {
            // Reject commands queued behind a stalled local client or issued
            // for a USB session that has since been replaced.
            if issued_ns < s.idle_since
                || !matches!(
                    crate::now_ns().checked_sub(issued_ns),
                    Some(0..=500_000_000)
                )
            {
                return Err(Fault::Expired);
            }
            if !permitted {
                return Err(Fault::Denied);
            }
            if expired && request.action == Trust {
                return Err(Fault::Expired);
            }
            if request.peer.as_ref() != peer || (!connected && request.action != Stop) {
                return Err(Fault::Conflict);
            }
        }
        match request.action {
            View if request.peer.is_none() => (),
            Stop if trusted.is_some() || s.stage != Stage::Off => {
                s.reset(Stage::Off);
                if trusted.is_some() {
                    self.params.remove(KEY).map_err(|_| Fault::Unavailable)?;
                    trusted = None;
                }
            }
            Trust if s.stage == Stage::Confirm && trusted.is_none() && s.candidate.is_some() => {
                let rust_peer = s.candidate.clone().ok_or(Fault::Conflict)?;
                let bytes = serde_json::to_vec(&Pin {
                    rust_peer: rust_peer.clone(),
                })
                .map_err(|_| Fault::Unavailable)?;
                self.params
                    .put(KEY, &bytes)
                    .map_err(|_| Fault::Unavailable)?;
                trusted = Some(rust_peer);
                s.reset(Stage::Paired);
            }
            Find | Sync
                if s.stage != Stage::Search
                    && ((request.action == Find && peer.is_none())
                        || (request.action == Sync
                            && trusted.is_some()
                            && s.stage != Stage::Different)) =>
            {
                s.reset(Stage::Search);
                s.deadline = Some(Instant::now() + WINDOW);
                s.queued = Some(match trusted.clone() {
                    Some(peer) => Intent::Sync(peer),
                    None => Intent::Find,
                });
                self.wake.store(true, Ordering::Release);
            }
            _ => return Err(Fault::Conflict),
        }
        let stage = if !connected {
            Stage::Disconnected
        } else if s.stage == Stage::Off && trusted.is_some() {
            Stage::Paired
        } else {
            s.stage
        };
        Ok(self::View {
            enabled,
            editable: permitted && connected,
            state: stage,
            trusted: connected && trusted.is_some(),
            peer: if connected {
                trusted.or_else(|| s.candidate.clone())
            } else {
                None
            },
        })
    }
}

#[derive(Clone)]
pub struct Service(pub(super) Arc<Shared>);

#[derive(Clone)]
pub(crate) struct Job {
    generation: u64,
    peer: Option<String>,
    owner: Arc<Shared>,
}

impl Job {
    fn current(&self, state: &State) -> bool {
        state.generation == self.generation
            && state.stage == Stage::Search
            && state.deadline.is_some_and(|end| Instant::now() < end)
            && matches!(self.owner.gates(state), (true, true, true))
            && pin(&self.owner.params) == self.peer
    }

    // Serialize the final check and submission with stop. Never hold this
    // guard while collecting a profile or waiting for a peer response.
    pub(crate) fn authorize(&self) -> Option<impl Drop + '_> {
        let state = self.owner.state.lock().ok()?;
        self.current(&state).then_some(state)
    }

    fn valid(&self) -> bool {
        self.owner.state.lock().is_ok_and(|s| self.current(&s))
    }

    fn finish(self, stage: Stage, candidate: Option<String>) {
        if let Ok(mut s) = self.owner.state.lock() {
            if self.current(&s) {
                s.reset(stage);
                if stage == Stage::Confirm {
                    s.candidate = candidate;
                    s.deadline = Some(Instant::now() + CONFIRM);
                }
            } else if s.generation == self.generation {
                s.reset(Stage::Off);
            }
        }
    }
}

type Packet = Result<String, Stage>;

pub(crate) struct Session {
    service: Service,
    connected: Connected,
    idle: bool,
    pending: Option<(Job, mpsc::Receiver<Packet>)>,
}

impl Service {
    #[cfg(test)]
    pub(crate) fn test_request(&self, request: Request) -> Result<View, Fault> {
        self.0.request(request)
    }

    pub(crate) fn session(&self, connected: Connected) -> Session {
        Session {
            service: self.clone(),
            connected,
            idle: false,
            pending: None,
        }
    }
}

impl Session {
    pub(crate) fn preparing(&self) -> bool {
        self.pending.is_some()
    }
    pub(crate) fn pause(&mut self) {
        if self.idle {
            if let Ok(mut s) = self.service.0.state.lock() {
                s.connected = None;
                s.reset(Stage::Off);
            }
            self.pending = None;
            self.idle = false;
        }
    }

    // Called only between modeld sessions. No D-Bus work runs on the USB owner.
    pub(crate) fn poll(
        &mut self,
        mut exchange: impl FnMut(&str, &Job) -> Result<serde_json::Value, Stage>,
        prepare: impl FnOnce(Offer, &dyn Fn() -> bool) -> Packet + Send + 'static,
    ) {
        let owner = &self.service.0;
        if !self.idle {
            let Ok(mut s) = owner.state.lock() else {
                return;
            };
            s.connected = Some(self.connected.clone());
            s.idle_since = crate::now_ns();
            s.reset(Stage::Off);
            self.idle = true;
        }
        if let Some((job, rx)) = self.pending.take() {
            if job.valid() {
                let stage = match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {
                        self.pending = Some((job, rx));
                        return;
                    }
                    Err(_) => Stage::Failed,
                    Ok(Err(stage)) => stage,
                    Ok(Ok(packet)) => match exchange(&packet, &job) {
                        Ok(reply) if reply["queued"] == true => Stage::Sent,
                        Ok(_) => Stage::Busy,
                        Err(stage) => stage,
                    },
                };
                job.finish(stage, None);
            } else {
                job.finish(Stage::Failed, None);
            }
        }
        if !owner.wake.swap(false, Ordering::AcqRel) {
            return;
        }
        let job = {
            let Ok(mut s) = owner.state.lock() else {
                return;
            };
            let peer = match s.queued.take() {
                Some(Intent::Sync(peer)) => Some(peer),
                Some(Intent::Find) => None,
                None => return,
            };
            Job {
                generation: s.generation,
                peer,
                owner: owner.clone(),
            }
        };
        if !job.valid() {
            return job.finish(Stage::Failed, None);
        }
        let offer = match exchange("offer", &job).and_then(Offer::parse) {
            Ok(offer) => offer,
            Err(stage) => return job.finish(stage, None),
        };
        let fingerprint = offer.fingerprint();
        match &job.peer {
            None => return job.finish(Stage::Confirm, Some(fingerprint)),
            Some(peer) if *peer != fingerprint => return job.finish(Stage::Different, None),
            _ => (),
        }
        if !job.valid() {
            return job.finish(Stage::Failed, None);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let check = job.clone();
        let worker = std::thread::Builder::new()
            .name("jetlink-wifi-seal".into())
            .spawn(move || {
                let result = prepare(offer, &|| check.valid());
                let _ = tx.send(result);
            });
        if worker.is_err() {
            return job.finish(Stage::Failed, None);
        }
        self.pending = Some((job, rx));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.pause();
    }
}

#[cfg(test)]
#[path = "approval_tests.rs"]
mod tests;
