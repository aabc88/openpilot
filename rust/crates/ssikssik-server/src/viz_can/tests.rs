use super::{
    http,
    hub::{BrandReader, Clock, Messaging, Pending, Socket, VizHub},
    is_wanted, mux, pack_raw, pack_records, CanBatch, CanFrame, ClientKind, Service, CAN_NAME,
    MAX_FRAMES, SERVICE_INTERVALS, VERSION,
};
use crate::Error;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use hyper::{header, Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use openpilot_cereal::log_capnp::event;
use std::{
    collections::BTreeMap,
    convert::Infallible,
    net::Ipv4Addr,
    rc::Rc,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
};
use tokio_tungstenite::tungstenite::Message;

fn unpack_batch(payload: &[u8]) -> Vec<(u8, u16, u16, Vec<u8>)> {
    assert!(payload.len() >= 5);
    assert_eq!(&payload[..3], &[b'V', b'C', VERSION]);
    let count = usize::from(u16::from_le_bytes([payload[3], payload[4]]));
    assert_eq!(payload.len(), 5 + 14 * count);
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let base = 5 + 14 * index;
        let bus = payload[base];
        let addr = u16::from_le_bytes([payload[base + 1], payload[base + 2]]);
        let age = u16::from_le_bytes([payload[base + 3], payload[base + 4]]);
        let len = usize::from(payload[base + 5]);
        assert!(len <= 8);
        let data = &payload[base + 6..base + 14];
        assert!(data[len..].iter().all(|&byte| byte == 0));
        out.push((bus, addr, age, data[..len].to_vec()));
    }
    out
}

fn demux(frame: &[u8]) -> (&str, &[u8]) {
    let len = usize::from(frame[0]);
    let name = std::str::from_utf8(&frame[1..1 + len]).expect("valid utf8 service name");
    (name, &frame[1 + len..])
}

fn can_event(mono_ns: u64, frames: &[(u32, u8, &[u8])]) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut root = message.init_root::<event::Builder<'_>>();
    root.set_log_mono_time(mono_ns);
    root.set_valid(true);
    let count = u32::try_from(frames.len()).expect("frame count fits u32");
    let mut list = root.init_can(count);
    for (index, &(address, src, dat)) in frames.iter().enumerate() {
        let mut row = list
            .reborrow()
            .get(u32::try_from(index).expect("index fits u32"));
        row.set_address(address);
        row.set_src(src);
        row.set_dat(dat);
    }
    capnp::serialize::write_message_to_words(&message)
}

fn car_state_event(mono_ns: u64) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    let mut root = message.init_root::<event::Builder<'_>>();
    root.set_log_mono_time(mono_ns);
    root.set_valid(true);
    let _ = root.init_car_state();
    capnp::serialize::write_message_to_words(&message)
}

#[derive(Clone)]
struct FakeClock {
    now_ns: Arc<AtomicU64>,
}

impl FakeClock {
    fn new(start_ns: u64) -> Self {
        Self {
            now_ns: Arc::new(AtomicU64::new(start_ns)),
        }
    }

    fn advance(&self, delta: Duration) {
        let delta_ns = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        self.now_ns.fetch_add(delta_ns, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ns(&self) -> u64 {
        self.now_ns.load(Ordering::SeqCst)
    }
}

struct SharedBrand(Arc<Mutex<String>>);

impl SharedBrand {
    fn new(brand: &str) -> Self {
        Self(Arc::new(Mutex::new(brand.to_owned())))
    }

    fn set(&self, brand: &str) {
        *self.0.lock().expect("brand lock") = brand.to_owned();
    }
}

impl BrandReader for SharedBrand {
    fn brand(&self) -> String {
        self.0.lock().expect("brand lock").clone()
    }
}

#[derive(Default)]
struct FakeFeedState {
    service_payloads: BTreeMap<&'static str, Option<Vec<u8>>>,
    reads: BTreeMap<&'static str, usize>,
    can_queue: Vec<Vec<u8>>,
    can_drains: usize,
}

#[derive(Clone, Default)]
struct FakeMessaging {
    state: Arc<Mutex<FakeFeedState>>,
}

impl FakeMessaging {
    fn with_services(services: &[(&'static str, Option<Vec<u8>>)], can_raws: Vec<Vec<u8>>) -> Self {
        let mut state = FakeFeedState::default();
        for (name, payload) in services {
            state.service_payloads.insert(*name, payload.clone());
        }
        state.can_queue = can_raws;
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    fn set_service(&self, name: &'static str, payload: Option<Vec<u8>>) {
        self.state
            .lock()
            .expect("feed lock")
            .service_payloads
            .insert(name, payload);
    }

    fn push_can(&self, raw: Vec<u8>) {
        self.state.lock().expect("feed lock").can_queue.push(raw);
    }

    fn reads(&self, name: &'static str) -> usize {
        self.state
            .lock()
            .expect("feed lock")
            .reads
            .get(name)
            .copied()
            .unwrap_or(0)
    }

    fn drains(&self) -> usize {
        self.state.lock().expect("feed lock").can_drains
    }
}

struct FakeSocket {
    name: &'static str,
    state: Arc<Mutex<FakeFeedState>>,
}

impl Socket for FakeSocket {
    fn receive_non_blocking(&mut self) -> Option<Vec<u8>> {
        let mut state = self.state.lock().expect("feed lock");
        *state.reads.entry(self.name).or_insert(0) += 1;
        state
            .service_payloads
            .get(self.name)
            .and_then(|value| value.clone())
    }
}

impl Messaging for FakeMessaging {
    fn sub_sock(&mut self, name: &'static str, _conflate: bool) -> Option<Box<dyn Socket>> {
        Some(Box::new(FakeSocket {
            name,
            state: Arc::clone(&self.state),
        }))
    }

    fn drain_sock_raw(&mut self, _sock: &mut dyn Socket) -> Vec<Vec<u8>> {
        let mut state = self.state.lock().expect("feed lock");
        state.can_drains += 1;
        std::mem::take(&mut state.can_queue)
    }
}

#[test]
fn wanted_sets_cover_live_view_inputs() {
    for addr in [
        0x420, 0x421, 0x426, 0x427, 0x42C, 0x440, 0x441, 0x446, 0x44C, 0x350, 0x352, 0x354,
        0x355, 0x356, 0x135, 0x460, 0x461, 0x474, 0x47F,
    ] {
        assert!(is_wanted(1, addr), "bus 1 addr {addr:#x} should be wanted");
    }
    for addr in [0x140, 0x142, 0x1F5, 0x3FC] {
        assert!(is_wanted(0, addr), "bus 0 addr {addr:#x} should be wanted");
    }
    assert!(is_wanted(2, 0x510));

    // Boundaries and wrong buses must be excluded.
    for (bus, addr) in [
        (1, 0x34F),
        (1, 0x357),
        (1, 0x42D),
        (1, 0x44D),
        (1, 0x480),
        (1, 0x184),
        (0, 0x421),
        (0, 0x510),
        (2, 0x421),
        (3, 0x510),
        (129, 0x461),
    ] {
        assert!(
            !is_wanted(bus, addr),
            "bus {bus} addr {addr:#x} should not be wanted"
        );
    }
}

#[test]
fn records_keep_wanted_frames_with_age_and_clamping() {
    let now = 10_000_000_000_u64;
    let batches = vec![
        CanBatch {
            log_mono_time: now - 30_000_000,
            frames: vec![
                CanFrame {
                    address: 0x421,
                    dat: vec![0x01; 8],
                    src: 1,
                },
                CanFrame {
                    address: 0x421,
                    dat: vec![0x02; 8],
                    src: 0,
                },
                CanFrame {
                    address: 0x184,
                    dat: vec![0x00; 8],
                    src: 1,
                },
            ],
        },
        CanBatch {
            log_mono_time: now - 5_000_000,
            frames: vec![
                CanFrame {
                    address: 0x510,
                    dat: vec![0x03; 3],
                    src: 2,
                },
                CanFrame {
                    address: 0x3FC,
                    dat: vec![0x04; 8],
                    src: 0,
                },
                CanFrame {
                    address: 0x461,
                    dat: vec![0x05; 8],
                    src: 129,
                },
                CanFrame {
                    address: 0x135,
                    dat: vec![0x06; 12],
                    src: 1,
                },
            ],
        },
    ];
    let packed = pack_records(&batches, now).expect("wanted frames present");
    assert_eq!(
        unpack_batch(&packed),
        vec![
            (1, 0x421, 30, vec![0x01; 8]),
            (2, 0x510, 5, vec![0x03; 3]),
            (0, 0x3FC, 5, vec![0x04; 8]),
        ]
    );
    assert!(pack_records(
        &[CanBatch {
            log_mono_time: 0,
            frames: vec![CanFrame {
                address: 0x184,
                dat: vec![0; 8],
                src: 1,
            }],
        }],
        0,
    )
    .is_none());

    // Negative age clamps to 0, overflow age clamps to u16::MAX.
    let clamped = pack_records(
        &[
            CanBatch {
                log_mono_time: 5_000_000_000,
                frames: vec![CanFrame {
                    address: 0x510,
                    dat: vec![0xAA],
                    src: 2,
                }],
            },
            CanBatch {
                log_mono_time: 0,
                frames: vec![CanFrame {
                    address: 0x510,
                    dat: vec![0xBB],
                    src: 2,
                }],
            },
        ],
        100_000_000_000,
    )
    .expect("clamped batch");
    let unpacked = unpack_batch(&clamped);
    assert_eq!(unpacked[0].2, 65535);
    assert_eq!(unpacked[1].2, 65535);

    let future = pack_records(
        &[CanBatch {
            log_mono_time: 5_000_000_000,
            frames: vec![CanFrame {
                address: 0x510,
                dat: vec![0xCC],
                src: 2,
            }],
        }],
        1_000_000_000,
    )
    .expect("future batch");
    assert_eq!(unpack_batch(&future)[0].2, 0);
}

#[test]
fn pack_raw_matches_pack_records_and_handles_edge_cases() {
    let raws = vec![
        can_event(
            1_000_000,
            &[
                (0x421, 1, &[0x11; 8]),
                (0x184, 1, &[0x22; 8]),
                (0x510, 2, &[0x33; 3]),
                (0x427, 0, &[0x44; 8]),
            ],
        ),
        can_event(2_000_000, &[]),
        can_event(
            3_000_000,
            &[
                (0x135, 1, &[]),
                (0x3FC, 0, &[0x55; 8]),
                (0x352, 1, &[0x66; 12]),
                (0x461, 129, &[0x77; 8]),
            ],
        ),
    ];
    let now = 9_000_000_u64;
    let raw_packed = pack_raw(&raws, now).expect("packed raw batch");
    let expected_batches = vec![
        CanBatch {
            log_mono_time: 1_000_000,
            frames: vec![
                CanFrame {
                    address: 0x421,
                    dat: vec![0x11; 8],
                    src: 1,
                },
                CanFrame {
                    address: 0x510,
                    dat: vec![0x33; 3],
                    src: 2,
                },
            ],
        },
        CanBatch {
            log_mono_time: 3_000_000,
            frames: vec![
                CanFrame {
                    address: 0x135,
                    dat: vec![],
                    src: 1,
                },
                CanFrame {
                    address: 0x3FC,
                    dat: vec![0x55; 8],
                    src: 0,
                },
            ],
        },
    ];
    assert_eq!(
        Some(raw_packed.clone()),
        pack_records(&expected_batches, now)
    );
    assert_eq!(
        unpack_batch(&raw_packed),
        vec![
            (1, 0x421, 8, vec![0x11; 8]),
            (2, 0x510, 8, vec![0x33; 3]),
            (1, 0x135, 6, vec![]),
            (0, 0x3FC, 6, vec![0x55; 8]),
        ]
    );

    // Truncated and non-can events are ignored without losing valid events.
    let valid = can_event(5_000_000, &[(0x421, 1, &[0x99; 8])]);
    let truncated = valid[..valid.len() - 8].to_vec();
    let other_event = car_state_event(5_000_000);
    let mixed = pack_raw(&[truncated, other_event, valid], 10_000_000).expect("valid kept");
    assert_eq!(unpack_batch(&mixed), vec![(1, 0x421, 5, vec![0x99; 8])]);

    // MAX_FRAMES cap truncates cleanly at 4000 records.
    let many_frames: Vec<(u32, u8, &[u8])> = (0..MAX_FRAMES + 100)
        .map(|_| (0x421_u32, 1_u8, &[0x01, 0x02][..]))
        .collect();
    let huge = pack_raw(&[can_event(1_000_000, &many_frames)], 2_000_000).expect("capped batch");
    assert_eq!(huge.len(), 5 + 14 * MAX_FRAMES);
    assert_eq!(
        usize::from(u16::from_le_bytes([huge[3], huge[4]])),
        MAX_FRAMES
    );
}

#[test]
fn mux_encodes_length_prefixed_name_and_payload() {
    assert_eq!(mux("carState", b"xy"), b"\x08carStatexy");
    let frame = mux(CAN_NAME, b"VC\x02\x00\x00");
    assert_eq!(demux(&frame), (CAN_NAME, &b"VC\x02\x00\x00"[..]));
}

#[test]
fn viz_hub_multiplexes_services_and_can_at_fixed_cadence() {
    let services: Vec<(&'static str, Option<Vec<u8>>)> = SERVICE_INTERVALS
        .iter()
        .map(|&(name, _)| {
            (
                name,
                if name == "radarState" {
                    None
                } else {
                    Some(name.as_bytes().to_vec())
                },
            )
        })
        .collect();
    let messaging = FakeMessaging::with_services(
        &services,
        vec![can_event(1_000_000, &[(0x421, 1, &[0x11; 8])])],
    );
    let clock = FakeClock::new(10_000_000);
    let brand = Arc::new(SharedBrand::new("gm"));
    let mut hub = VizHub::new(
        Box::new(messaging.clone()),
        brand,
        Box::new(clock.clone()),
    );

    let viz = Rc::new(Pending::new(ClientKind::Viz));
    let raw_can = Rc::new(Pending::new(ClientKind::Can));
    let viz_navi = Rc::new(Pending::new(ClientKind::VizNavi));
    hub.register(1, Rc::clone(&viz));
    hub.register(2, Rc::clone(&raw_can));
    hub.register(3, Rc::clone(&viz_navi));

    let mut viz_sent = Vec::new();
    let mut can_sent = Vec::new();
    let mut navi_sent = Vec::new();
    for step in 0..5 {
        if step > 0 {
            clock.advance(Duration::from_millis(100));
        }
        let sleep = hub.tick_sync().expect("active tick");
        assert_eq!(sleep, Duration::from_millis(100));
        viz_sent.extend(viz.drain());
        can_sent.extend(raw_can.drain());
        navi_sent.extend(viz_navi.drain());
    }

    let viz_names: Vec<&str> = viz_sent.iter().map(|frame| demux(frame).0).collect();
    assert_eq!(viz_names.iter().filter(|&&name| name == CAN_NAME).count(), 1);
    let can_index = viz_names
        .iter()
        .position(|&name| name == CAN_NAME)
        .expect("vizCan present");
    assert_eq!(can_sent.len(), 1);
    assert_eq!(can_sent[0].as_ref(), demux(&viz_sent[can_index]).1);
    assert!(!viz_names.contains(&"radarState"));
    assert_eq!(
        viz_names.iter().filter(|&&name| name == "carState").count(),
        5
    );
    assert_eq!(
        viz_names
            .iter()
            .filter(|&&name| name == "carControl")
            .count(),
        3
    );
    assert_eq!(
        viz_names
            .iter()
            .filter(|&&name| name == "selfdriveState")
            .count(),
        2
    );
    assert_eq!(
        viz_names
            .iter()
            .filter(|&&name| name == "carrotMan")
            .count(),
        1
    );
    // Silent radarState is read only at its own fixed 100 ms cadence.
    assert_eq!(messaging.reads("radarState"), 5);

    let navi_names: Vec<&str> = navi_sent.iter().map(|frame| demux(frame).0).collect();
    assert!(!viz_names.contains(&"carrotNavi"));
    assert_eq!(
        navi_names
            .iter()
            .filter(|&&name| name == "carrotNavi")
            .count(),
        1
    );
    let navi_without_opt_in: Vec<&str> = navi_names
        .iter()
        .copied()
        .filter(|&name| name != "carrotNavi")
        .collect();
    assert_eq!(navi_without_opt_in, viz_names);

    // At 1000 ms (600 ms further from t=400 ms), carrotNavi ticks a second time.
    clock.advance(Duration::from_millis(600));
    let _ = hub.tick_sync();
    let later_navi: Vec<Bytes> = viz_navi.drain();
    assert_eq!(
        later_navi
            .iter()
            .filter(|frame| demux(frame).0 == "carrotNavi")
            .count(),
        1
    );
}

#[test]
fn other_brands_get_generic_services_without_gm_frames_and_recheck_after_5s() {
    let services: Vec<(&'static str, Option<Vec<u8>>)> = SERVICE_INTERVALS
        .iter()
        .map(|&(name, _)| (name, Some(name.as_bytes().to_vec())))
        .collect();
    let messaging = FakeMessaging::with_services(
        &services,
        vec![can_event(1_000_000, &[(0x421, 1, &[0x31; 8])])],
    );
    let clock = FakeClock::new(10_000_000);
    let brand = Arc::new(SharedBrand::new("hyundai"));
    let mut hub = VizHub::new(
        Box::new(messaging.clone()),
        Arc::clone(&brand) as Arc<dyn BrandReader>,
        Box::new(clock.clone()),
    );
    let viz = Rc::new(Pending::new(ClientKind::Viz));
    hub.register(1, Rc::clone(&viz));

    let mut frames = Vec::new();
    for step in 0..3 {
        if step > 0 {
            clock.advance(Duration::from_millis(100));
        }
        let _ = hub.tick_sync();
        frames.extend(viz.drain());
    }
    let names: Vec<&str> = frames.iter().map(|frame| demux(frame).0).collect();
    assert!(names.contains(&"radarState"));
    assert!(names.contains(&"carState"));
    assert!(!names.contains(&CAN_NAME));
    assert_eq!(messaging.drains(), 0);
    assert!(!hub.has_can_sock());

    // Brand switch is noticed on the next 5s re-check, not before.
    brand.set("gm");
    clock.advance(Duration::from_secs(4));
    let _ = hub.tick_sync();
    let before_recheck = viz.drain();
    assert!(!before_recheck.iter().any(|frame| demux(frame).0 == CAN_NAME));
    assert_eq!(messaging.drains(), 0);

    clock.advance(Duration::from_secs(1));
    let _ = hub.tick_sync();
    let after_recheck = viz.drain();
    assert!(after_recheck.iter().any(|frame| demux(frame).0 == CAN_NAME));
    assert_eq!(messaging.drains(), 1);
    assert!(hub.has_can_sock());
}

#[test]
fn viz_hub_slows_down_when_car_is_off_and_wakes_on_car_state() {
    let messaging = FakeMessaging::with_services(&[], Vec::new());
    let clock = FakeClock::new(1_000_000_000);
    let brand = Arc::new(SharedBrand::new("gm"));
    let mut hub = VizHub::new(
        Box::new(messaging.clone()),
        brand,
        Box::new(clock.clone()),
    );
    let viz = Rc::new(Pending::new(ClientKind::Viz));
    hub.register(1, Rc::clone(&viz));

    let mut elapsed = Duration::ZERO;
    let mut idle_ticks = 0_usize;
    while elapsed <= Duration::from_millis(3600) {
        let sleep = hub.tick_sync().expect("client registered");
        if sleep == Duration::from_millis(500) {
            idle_ticks += 1;
            assert!(!hub.has_can_sock(), "CAN socket must be released while idle");
        }
        assert!(viz.drain().is_empty());
        clock.advance(sleep);
        elapsed += sleep;
    }

    // ~2s at 10 Hz (21 ticks), then 2 Hz: matches test_viz_can.py bounds.
    assert!(idle_ticks >= 3);
    assert!(messaging.reads("carState") <= 26);
    assert!(messaging.drains() <= 22);
    assert!(messaging.reads("modelV2") <= 22);

    // Car turns on: carState data immediately wakes hub back to 100 ms and reopens CAN.
    messaging.set_service("carState", Some(b"carState".to_vec()));
    messaging.push_can(can_event(clock.now_ns(), &[(0x421, 1, &[0x22; 8])]));
    let wake_sleep = hub.tick_sync().expect("woke tick");
    assert_eq!(wake_sleep, Duration::from_millis(100));
    assert!(hub.has_can_sock());
    let woke = viz.drain();
    let woke_names: Vec<&str> = woke.iter().map(|frame| demux(frame).0).collect();
    assert!(woke_names.contains(&"carState"));
    assert!(woke_names.contains(&CAN_NAME));
}

#[test]
fn can_only_client_polls_car_state_for_liveness_without_sending_it() {
    let messaging = FakeMessaging::with_services(
        &[("carState", Some(b"car".to_vec()))],
        vec![can_event(1_000_000, &[(0x510, 2, &[0xAA, 0xBB])])],
    );
    let clock = FakeClock::new(2_000_000);
    let brand = Arc::new(SharedBrand::new("gm"));
    let mut hub = VizHub::new(
        Box::new(messaging.clone()),
        brand,
        Box::new(clock),
    );
    let can = Rc::new(Pending::new(ClientKind::Can));
    hub.register(1, Rc::clone(&can));

    let sleep = hub.tick_sync().expect("active tick");
    assert_eq!(sleep, Duration::from_millis(100));
    assert_eq!(messaging.reads("carState"), 1);
    assert_eq!(messaging.reads("modelV2"), 0);
    let sent = can.drain();
    assert_eq!(sent.len(), 1);
    assert_eq!(unpack_batch(&sent[0]), vec![(2, 0x510, 1, vec![0xAA, 0xBB])]);
}

#[test]
fn unregister_last_client_releases_all_sockets_and_resets_state() {
    let services: Vec<(&'static str, Option<Vec<u8>>)> = SERVICE_INTERVALS
        .iter()
        .map(|&(name, _)| (name, Some(name.as_bytes().to_vec())))
        .collect();
    let messaging = FakeMessaging::with_services(&services, Vec::new());
    let clock = FakeClock::new(1_000_000);
    let brand = Arc::new(SharedBrand::new("gm"));
    let mut hub = VizHub::new(Box::new(messaging), brand, Box::new(clock.clone()));

    let navi = Rc::new(Pending::new(ClientKind::VizNavi));
    let can = Rc::new(Pending::new(ClientKind::Can));
    hub.register(1, Rc::clone(&navi));
    hub.register(2, Rc::clone(&can));
    let _ = hub.tick_sync();
    assert!(hub.has_can_sock());
    assert!(hub.open_service_socks().contains(&"carrotNavi"));

    // Leaving only CAN client drops non-carState service sockets on next tick.
    hub.unregister(1);
    clock.advance(Duration::from_millis(100));
    let _ = hub.tick_sync();
    assert_eq!(hub.open_service_socks(), vec!["carState"]);
    assert!(hub.has_can_sock());

    // Unregistering the last client immediately drops all sockets.
    hub.unregister(2);
    assert!(hub.is_empty());
    assert!(!hub.has_can_sock());
    assert!(hub.open_service_socks().is_empty());
}

#[test]
fn pending_conflates_slow_client_frames_per_key_and_preserves_order() {
    let pending = Pending::new(ClientKind::Viz);
    pending.push("carState", Bytes::from_static(b"cs1"));
    pending.push("modelV2", Bytes::from_static(b"mv1"));
    pending.push("carState", Bytes::from_static(b"cs2"));
    pending.push(CAN_NAME, Bytes::from_static(b"can1"));
    let drained: Vec<Vec<u8>> = pending.drain().into_iter().map(|b| b.to_vec()).collect();
    assert_eq!(
        drained,
        vec![b"mv1".to_vec(), b"cs2".to_vec(), b"can1".to_vec()]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn http_route_validation_and_hello_json() -> Result<(), Error> {
    assert!(http::matches("/ws/viz"));
    assert!(http::matches("/ws/viz_can"));
    assert!(!http::matches("/ws/viz/extra"));
    assert!(!http::matches("/ws/raw_multiplex"));

    let plain: serde_json::Value =
        serde_json::from_str(&http::viz_hello(false)?).expect("valid plain hello");
    assert_eq!(plain["type"], "hello");
    assert_eq!(plain["stream"], "viz");
    assert_eq!(plain["version"], 1);
    assert_eq!(plain["can"], CAN_NAME);
    assert_eq!(plain["canVersion"], VERSION);
    assert_eq!(plain["canIntervalMs"], 100);
    assert!(plain["services"].get("carState").is_some());
    assert!(plain["services"].get("carrotNavi").is_none());

    let navi: serde_json::Value =
        serde_json::from_str(&http::viz_hello(true)?).expect("valid navi hello");
    assert_eq!(navi["services"]["carrotNavi"], 1.0);

    let can: serde_json::Value =
        serde_json::from_str(&http::viz_can_hello()?).expect("valid can hello");
    assert_eq!(can["type"], "hello");
    assert_eq!(can["stream"], "viz_can");
    assert_eq!(can["version"], VERSION);
    assert_eq!(can["intervalMs"], 100);

    // 405 on POST.
    let post_req = Request::builder()
        .method(Method::POST)
        .uri("/ws/viz")
        .body(())
        .expect("request");
    let post_res = http::handle(post_req, None).await;
    assert_eq!(post_res.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        post_res
            .headers()
            .get(header::ALLOW)
            .and_then(|v| v.to_str().ok()),
        Some("GET,HEAD")
    );

    // 503 when service is unavailable.
    let unavail_req = Request::builder()
        .method(Method::GET)
        .uri("/ws/viz")
        .body(())
        .expect("request");
    let unavail_res = http::handle(unavail_req, None).await;
    assert_eq!(unavail_res.status(), StatusCode::SERVICE_UNAVAILABLE);

    // 400 when WebSocket upgrade headers are missing.
    let service = Service::start_with(|| {
        VizHub::new(
            Box::new(FakeMessaging::default()),
            Arc::new(SharedBrand::new("gm")),
            Box::new(FakeClock::new(0)),
        )
    })?;
    let bad_req = Request::builder()
        .method(Method::GET)
        .uri("/ws/viz_can")
        .body(())
        .expect("request");
    let bad_res = http::handle(bad_req, Some(Arc::clone(&service))).await;
    assert_eq!(bad_res.status(), StatusCode::BAD_REQUEST);
    service.shutdown().await?;
    Ok(())
}

async fn wait_idle(service: &Service) -> Result<(), Error> {
    let mut changes = service.subscribe();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !service.is_idle() {
            if changes.changed().await.is_err() {
                break;
            }
        }
    })
    .await
    .map_err(|error| Error::Source(error.to_string()))?;
    assert!(service.is_idle());
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn ws_viz_and_ws_viz_can_end_to_end_over_tcp() -> Result<(), Error> {
    let services: Vec<(&'static str, Option<Vec<u8>>)> = SERVICE_INTERVALS
        .iter()
        .map(|&(name, _)| (name, Some(name.as_bytes().to_vec())))
        .collect();
    let messaging = FakeMessaging::with_services(
        &services,
        vec![can_event(1_000_000, &[(0x421, 1, &[0xAB; 8])])],
    );
    let messaging_for_hub = messaging.clone();
    let service = Service::start_with(move || {
        VizHub::new(
            Box::new(messaging_for_hub),
            Arc::new(SharedBrand::new("gm")),
            Box::new(FakeClock::new(5_000_000)),
        )
    })?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let server_service = Arc::clone(&service);
    let mut connections = JoinSet::new();
    let accept_task = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let svc = Arc::clone(&server_service);
            connections.spawn(async move {
                let handler = hyper::service::service_fn(move |request| {
                    let svc = Arc::clone(&svc);
                    async move { Ok::<_, Infallible>(http::handle(request, Some(svc)).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(socket), handler)
                    .with_upgrades()
                    .await;
            });
        }
        while connections.join_next().await.is_some() {}
    });

    // 1. /ws/viz without ?navi=1
    let socket = TcpStream::connect(address).await?;
    let (mut plain_ws, response) =
        tokio_tungstenite::client_async(format!("ws://{address}/ws/viz"), socket)
            .await
            .map_err(|error| Error::Source(error.to_string()))?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    let hello_msg = tokio::time::timeout(Duration::from_secs(2), plain_ws.next())
        .await
        .map_err(|error| Error::Source(error.to_string()))?
        .expect("hello frame")
        .map_err(|error| Error::Source(error.to_string()))?;
    let Message::Text(hello_text) = hello_msg else {
        panic!("expected text hello, got {hello_msg:?}");
    };
    let plain_hello: serde_json::Value =
        serde_json::from_str(hello_text.as_ref()).expect("plain hello json");
    assert_eq!(plain_hello["stream"], "viz");
    assert!(plain_hello["services"].get("carrotNavi").is_none());

    let mut plain_names = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    while tokio::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, plain_ws.next()).await {
            Ok(Some(Ok(Message::Binary(data)))) => {
                plain_names.push(demux(data.as_ref()).0.to_owned());
            }
            _ => break,
        }
    }
    let _ = plain_ws.send(Message::Close(None)).await;
    drop(plain_ws);
    wait_idle(&service).await?;
    assert!(plain_names.iter().any(|name| name == "carState"));
    assert!(plain_names.iter().any(|name| name == CAN_NAME));
    assert!(!plain_names.iter().any(|name| name == "carrotNavi"));

    // 2. /ws/viz?navi=1
    let socket = TcpStream::connect(address).await?;
    let (mut navi_ws, response) =
        tokio_tungstenite::client_async(format!("ws://{address}/ws/viz?navi=1"), socket)
            .await
            .map_err(|error| Error::Source(error.to_string()))?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    let hello_msg = tokio::time::timeout(Duration::from_secs(2), navi_ws.next())
        .await
        .map_err(|error| Error::Source(error.to_string()))?
        .expect("navi hello")
        .map_err(|error| Error::Source(error.to_string()))?;
    let Message::Text(hello_text) = hello_msg else {
        panic!("expected text hello, got {hello_msg:?}");
    };
    let navi_hello: serde_json::Value =
        serde_json::from_str(hello_text.as_ref()).expect("navi hello json");
    assert_eq!(navi_hello["services"]["carrotNavi"], 1.0);

    let mut navi_names = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    while tokio::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, navi_ws.next()).await {
            Ok(Some(Ok(Message::Binary(data)))) => {
                navi_names.push(demux(data.as_ref()).0.to_owned());
            }
            _ => break,
        }
    }
    let _ = navi_ws.send(Message::Close(None)).await;
    drop(navi_ws);
    wait_idle(&service).await?;
    assert!(navi_names.iter().any(|name| name == "carrotNavi"));

    // 3. /ws/viz_can (raw CAN batch without mux prefix)
    messaging.push_can(can_event(2_000_000, &[(0x510, 2, &[0xDE, 0xAD])]));
    let socket = TcpStream::connect(address).await?;
    let (mut can_ws, response) =
        tokio_tungstenite::client_async(format!("ws://{address}/ws/viz_can"), socket)
            .await
            .map_err(|error| Error::Source(error.to_string()))?;
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    let hello_msg = tokio::time::timeout(Duration::from_secs(2), can_ws.next())
        .await
        .map_err(|error| Error::Source(error.to_string()))?
        .expect("can hello")
        .map_err(|error| Error::Source(error.to_string()))?;
    let Message::Text(hello_text) = hello_msg else {
        panic!("expected text hello, got {hello_msg:?}");
    };
    let can_hello: serde_json::Value =
        serde_json::from_str(hello_text.as_ref()).expect("can hello json");
    assert_eq!(can_hello["stream"], "viz_can");
    assert_eq!(can_hello["version"], VERSION);
    assert_eq!(can_hello["intervalMs"], 100);

    let batch_msg = tokio::time::timeout(Duration::from_secs(2), can_ws.next())
        .await
        .map_err(|error| Error::Source(error.to_string()))?
        .expect("can batch")
        .map_err(|error| Error::Source(error.to_string()))?;
    let Message::Binary(batch_bytes) = batch_msg else {
        panic!("expected binary CAN batch, got {batch_msg:?}");
    };
    assert_eq!(
        unpack_batch(batch_bytes.as_ref()),
        vec![(2, 0x510, 3, vec![0xDE, 0xAD])]
    );
    let _ = can_ws.send(Message::Close(None)).await;
    drop(can_ws);
    wait_idle(&service).await?;

    let _ = tokio::time::timeout(Duration::from_secs(2), accept_task).await;
    service.shutdown().await?;
    assert!(service.is_idle());
    Ok(())
}
