//! Shared polling hub (`VizHub`) for `/ws/viz` and `/ws/viz_can`.
use super::{
    is_opt_in_service,
    pack::{mux, pack_raw},
    ClientKind, CAN_NAME,
};
use crate::web_sound::socket;
use bytes::Bytes;
use futures_util::SinkExt;
use openpilot_msgq::Subscriber;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

const SERVICE_SPECS_MS: [(&str, u64); 7] = [
    ("carState", 100),
    ("modelV2", 100),
    ("radarState", 100),
    ("carControl", 200),
    ("selfdriveState", 400),
    ("carrotMan", 500),
    ("carrotNavi", 1000),
];
const CADENCE_MARGIN_MS: u64 = 20;
const BRAND_CHECK_INTERVAL_NS: u64 = 5_000_000_000;
const IDLE_AFTER_NS: u64 = 2_000_000_000;
const TICK_NS: u64 = 100_000_000;
const IDLE_TICK_NS: u64 = 500_000_000;
const MIN_SLEEP_NS: u64 = 5_000_000;
const SEND_TIMEOUT: Duration = Duration::from_millis(750);

pub trait Socket {
    fn receive_non_blocking(&mut self) -> Option<Vec<u8>>;
}

pub trait Messaging {
    fn sub_sock(&mut self, name: &'static str, conflate: bool) -> Option<Box<dyn Socket>>;

    fn drain_sock_raw(&mut self, sock: &mut dyn Socket) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(bytes) = sock.receive_non_blocking() {
            out.push(bytes);
        }
        out
    }
}

pub trait BrandReader: Send + Sync {
    fn brand(&self) -> String;
}

pub trait Clock {
    fn now_ns(&self) -> u64;
}

struct MsgqSocket(Subscriber);

impl Socket for MsgqSocket {
    fn receive_non_blocking(&mut self) -> Option<Vec<u8>> {
        self.0.receive(Duration::ZERO).ok().flatten()
    }
}

pub struct MsgqMessaging;

impl Messaging for MsgqMessaging {
    fn sub_sock(&mut self, name: &'static str, conflate: bool) -> Option<Box<dyn Socket>> {
        let capacity = openpilot_messaging::services::lookup(name)
            .map_or(1024 * 1024, |service| service.queue_size);
        Subscriber::for_runtime(name, conflate, capacity)
            .ok()
            .map(|socket| Box::new(MsgqSocket(socket)) as Box<dyn Socket>)
    }
}

pub struct ParamsBrandReader(pub Option<openpilot_params::Params>);

impl BrandReader for ParamsBrandReader {
    fn brand(&self) -> String {
        crate::settings_brand::Vehicle::brand_from_params(self.0.as_ref())
    }
}

pub struct MonotonicClock;

impl Clock for MonotonicClock {
    fn now_ns(&self) -> u64 {
        let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let secs = u64::try_from(time.tv_sec).unwrap_or(0);
        let nanos = u64::try_from(time.tv_nsec).unwrap_or(0);
        secs.saturating_mul(1_000_000_000).saturating_add(nanos)
    }
}

pub(crate) struct Pending {
    pub kind: ClientKind,
    frames: RefCell<VecDeque<(&'static str, Bytes)>>,
    ready: Notify,
}

impl Pending {
    pub fn new(kind: ClientKind) -> Self {
        Self {
            kind,
            frames: RefCell::new(VecDeque::new()),
            ready: Notify::new(),
        }
    }

    pub fn push(&self, key: &'static str, bytes: Bytes) {
        let mut frames = self.frames.borrow_mut();
        frames.retain(|(existing, _)| *existing != key);
        frames.push_back((key, bytes));
        self.ready.notify_one();
    }

    pub async fn send(&self, sink: socket::Sink) -> bool {
        loop {
            let notified = self.ready.notified();
            if self.frames.borrow().is_empty() {
                notified.await;
            }
            let next = self.frames.borrow_mut().pop_front().map(|(_, bytes)| bytes);
            let Some(bytes) = next else {
                continue;
            };
            if !matches!(
                tokio::time::timeout(SEND_TIMEOUT, async {
                    sink.lock().await.send(Message::Binary(bytes)).await
                })
                .await,
                Ok(Ok(()))
            ) {
                return false;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn drain(&self) -> Vec<Bytes> {
        self.frames
            .borrow_mut()
            .drain(..)
            .map(|(_, bytes)| bytes)
            .collect()
    }
}

pub(super) struct TickState {
    pub now_ns: u64,
    pub idle: bool,
    pub got: bool,
    pub need_brand_check: bool,
}

pub struct VizHub {
    clients: BTreeMap<u64, Rc<Pending>>,
    socks: BTreeMap<&'static str, Box<dyn Socket>>,
    next_read_ns: BTreeMap<&'static str, u64>,
    can_sock: Option<Box<dyn Socket>>,
    next_brand_check_ns: Option<u64>,
    gm: bool,
    last_data_ns: Option<u64>,
    messaging: Box<dyn Messaging>,
    brand_reader: Arc<dyn BrandReader>,
    clock: Box<dyn Clock>,
}

impl VizHub {
    pub fn new(
        messaging: Box<dyn Messaging>,
        brand_reader: Arc<dyn BrandReader>,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self {
            clients: BTreeMap::new(),
            socks: BTreeMap::new(),
            next_read_ns: BTreeMap::new(),
            can_sock: None,
            next_brand_check_ns: None,
            gm: false,
            last_data_ns: None,
            messaging,
            brand_reader,
            clock,
        }
    }

    pub(crate) fn register(&mut self, id: u64, pending: Rc<Pending>) {
        self.clients.insert(id, pending);
    }

    pub(crate) fn unregister(&mut self, id: u64) {
        self.clients.remove(&id);
        if self.clients.is_empty() {
            self.reset();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.clients.is_empty()
    }

    pub(super) fn brand_reader(&self) -> Arc<dyn BrandReader> {
        Arc::clone(&self.brand_reader)
    }

    pub fn reset(&mut self) {
        self.can_sock = None;
        self.socks.clear();
        self.next_read_ns.clear();
        self.next_brand_check_ns = None;
        self.gm = false;
        self.last_data_ns = None;
    }

    pub(super) fn poll_services(&mut self) -> Option<TickState> {
        if self.clients.is_empty() {
            self.reset();
            return None;
        }
        let now_ns = self.clock.now_ns();
        let last_data_ns = *self.last_data_ns.get_or_insert(now_ns);
        let idle = now_ns.saturating_sub(last_data_ns) > IDLE_AFTER_NS;
        let mut got = false;
        let want_services = self
            .clients
            .values()
            .any(|client| client.kind.wants_services());
        let want_navi = self.clients.values().any(|client| client.kind.wants_navi());
        if !want_services {
            self.socks.retain(|&name, _| name == "carState");
        } else if !want_navi {
            self.socks.remove("carrotNavi");
        }
        for &(svc, interval_ms) in &SERVICE_SPECS_MS {
            let is_car_state = svc == "carState";
            let is_opt_in = is_opt_in_service(svc);
            // car off: only the latest carState is checked (cheap, conflated) to notice the car starting
            if (!want_services && !is_car_state) || (idle && !is_car_state) {
                continue;
            }
            if self
                .next_read_ns
                .get(svc)
                .is_some_and(|&due| now_ns < due)
            {
                continue;
            }
            if is_opt_in && !want_navi {
                continue;
            }
            let cadence_ns = interval_ms
                .saturating_sub(CADENCE_MARGIN_MS)
                .saturating_mul(1_000_000);
            self.next_read_ns
                .insert(svc, now_ns.saturating_add(cadence_ns));
            if !self.socks.contains_key(svc) {
                if let Some(sock) = self.messaging.sub_sock(svc, true) {
                    self.socks.insert(svc, sock);
                }
            }
            let payload = self
                .socks
                .get_mut(svc)
                .and_then(|sock| sock.receive_non_blocking());
            if let Some(payload) = payload {
                if !payload.is_empty() {
                    got = true;
                    if want_services {
                        let frame = Bytes::from(mux(svc, &payload));
                        for client in self.clients.values() {
                            let matched = if is_opt_in {
                                client.kind.wants_navi()
                            } else {
                                client.kind.wants_services()
                            };
                            if matched {
                                client.push(svc, frame.clone());
                            }
                        }
                    }
                }
            }
        }
        // These frame IDs have different meanings on other brands. Keep generic services available to all.
        let brand_due = self
            .next_brand_check_ns
            .is_none_or(|due| now_ns >= due);
        let need_brand_check = brand_due && (!idle || got);
        if need_brand_check {
            self.next_brand_check_ns = Some(now_ns.saturating_add(BRAND_CHECK_INTERVAL_NS));
        }
        Some(TickState {
            now_ns,
            idle,
            got,
            need_brand_check,
        })
    }

    pub(super) fn poll_can_and_finish(
        &mut self,
        state: TickState,
        gm_update: Option<bool>,
    ) -> Option<Duration> {
        if let Some(gm) = gm_update {
            self.gm = gm;
        }
        if self.clients.is_empty() {
            self.reset();
            return None;
        }
        let mut got = state.got;
        if !self.gm || (state.idle && !got) {
            // stop reading CAN entirely while the car is off or brand is not GM
            self.can_sock = None;
        } else {
            if self.can_sock.is_none() {
                self.can_sock = self.messaging.sub_sock("can", false);
            }
            let raws = self
                .can_sock
                .as_deref_mut()
                .map(|can_sock| self.messaging.drain_sock_raw(can_sock))
                .unwrap_or_default();
            if !raws.is_empty() {
                let pack_now_ns = self.clock.now_ns();
                if let Some(payload) = pack_raw(&raws, pack_now_ns) {
                    got = true;
                    self.broadcast_can(payload);
                }
            }
        }
        if got {
            self.last_data_ns = Some(state.now_ns);
        }
        let last_data_ns = self.last_data_ns.unwrap_or(state.now_ns);
        let tick_ns = if state.now_ns.saturating_sub(last_data_ns) > IDLE_AFTER_NS {
            IDLE_TICK_NS
        } else {
            TICK_NS
        };
        let elapsed_ns = self.clock.now_ns().saturating_sub(state.now_ns);
        let sleep_ns = tick_ns.saturating_sub(elapsed_ns).max(MIN_SLEEP_NS);
        Some(Duration::from_nanos(sleep_ns))
    }

    fn broadcast_can(&self, payload: Vec<u8>) {
        let has_can = self
            .clients
            .values()
            .any(|client| client.kind == ClientKind::Can);
        let has_viz = self
            .clients
            .values()
            .any(|client| client.kind.wants_services());
        if has_viz {
            let muxed = Bytes::from(mux(CAN_NAME, &payload));
            for client in self
                .clients
                .values()
                .filter(|client| client.kind.wants_services())
            {
                client.push(CAN_NAME, muxed.clone());
            }
        }
        if has_can {
            let raw = Bytes::from(payload);
            for client in self
                .clients
                .values()
                .filter(|client| client.kind == ClientKind::Can)
            {
                client.push(CAN_NAME, raw.clone());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn tick_sync(&mut self) -> Option<Duration> {
        let state = self.poll_services()?;
        let gm_update = state
            .need_brand_check
            .then(|| self.brand_reader.brand() == "gm");
        self.poll_can_and_finish(state, gm_update)
    }

    #[cfg(test)]
    pub(crate) fn has_can_sock(&self) -> bool {
        self.can_sock.is_some()
    }

    #[cfg(test)]
    pub(crate) fn open_service_socks(&self) -> Vec<&'static str> {
        self.socks.keys().copied().collect()
    }
}
