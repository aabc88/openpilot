use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{sync::atomic::AtomicUsize, thread};

struct Fixture {
    _dir: tempfile::TempDir,
    params: Params,
    service: Service,
    session: Session,
    attached: Arc<AtomicBool>,
}

fn request(action: Action, peer: Option<&str>) -> Request {
    Request {
        action,
        peer: peer.map(str::to_owned),
    }
}

fn offer(key: u8) -> Value {
    json!({"key":STANDARD.encode([key;32]), "challenge":"12".repeat(16)})
}

fn never(_: Offer, _: &dyn Fn() -> bool) -> Packet {
    panic!("unexpected profile lookup")
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        params.put_bool(openpilot_ssikssik::USB, true).unwrap();
        params.put_bool("IsOffroad", true).unwrap();
        params.put_bool("IsOnroad", false).unwrap();
        let service = Service(Arc::new(Shared::new(params.clone())));
        let attached = Arc::new(AtomicBool::new(true));
        let check = attached.clone();
        let mut session = service.session(Arc::new(move || check.load(Ordering::Acquire)));
        session.poll(|_, _| panic!("idle must be silent"), never);
        Self {
            _dir: dir,
            params,
            service,
            session,
            attached,
        }
    }
    fn call(&self, action: Action, peer: Option<&str>) -> Result<View, Fault> {
        self.service.0.request(request(action, peer))
    }
    fn view(&self) -> View {
        self.call(Action::View, None).unwrap()
    }
    fn find(&mut self) -> String {
        self.call(Action::Find, None).unwrap();
        self.session.poll(
            |s, valid| {
                assert_eq!(s, "offer");
                assert!(valid.authorize().is_some());
                Ok(offer(3))
            },
            never,
        );
        let view = self.view();
        assert_eq!(view.state, Stage::Confirm);
        assert!(!view.trusted);
        view.peer.unwrap()
    }
    fn pair(&mut self) -> String {
        let peer = self.find();
        assert_eq!(
            self.call(Action::Trust, Some(&peer)).unwrap().state,
            Stage::Paired
        );
        peer
    }
}

#[test]
fn one_click_one_packet_no_retry_or_automatic_share() {
    let mut f = Fixture::new();
    let peer = f.pair();
    f.session.poll(|_, _| panic!("trust sent data"), never);
    assert_eq!(
        f.call(Action::Sync, Some(&"b".repeat(64))),
        Err(Fault::Conflict)
    );
    let n = Arc::new(AtomicUsize::new(0));
    let count = n.clone();
    f.call(Action::Sync, Some(&peer)).unwrap();
    assert_eq!(f.call(Action::Sync, Some(&peer)), Err(Fault::Conflict));
    f.session.poll(
        |s, _| {
            assert_eq!(s, "offer");
            Ok(offer(3))
        },
        move |_, valid| {
            assert!(valid());
            count.fetch_add(1, Ordering::Relaxed);
            Ok("sealed-fixture".into())
        },
    );
    let mut sent = 0;
    for _ in 0..200 {
        f.session.poll(
            |s, current| {
                assert!(current.authorize().is_some());
                assert_eq!(s, "sealed-fixture");
                sent += 1;
                Ok(json!({"queued":true,"extra":"PRIVATE"}))
            },
            never,
        );
        if sent > 0 {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!((n.load(Ordering::Relaxed), sent), (1, 1));
    assert_eq!(f.view().state, Stage::Sent);
    assert!(!serde_json::to_string(&f.view())
        .unwrap()
        .contains("PRIVATE"));
    assert!(f.params.get("SsikssikJetlinkWifiStatus").unwrap().is_none());
    let data: Value = serde_json::from_slice(&f.params.get(KEY).unwrap().unwrap()).unwrap();
    assert_eq!(data, json!({"rust_peer":peer}));
    f.session.pause();
    assert_eq!(f.view().state, Stage::Disconnected);
    f.session.poll(|_, _| panic!("reconnect sent data"), never);
    assert_eq!(f.view().state, Stage::Paired);
    f.call(Action::Stop, Some(&peer)).unwrap();
    assert!(f.params.get(KEY).unwrap().is_none());
    assert_eq!(f.view().state, Stage::Off);
}

#[test]
fn candidate_requires_live_confirmation_and_expires() {
    let mut f = Fixture::new();
    assert_eq!(f.call(Action::Find, Some("bad")), Err(Fault::Invalid));
    let peer = f.find();
    assert_eq!(
        f.call(Action::Trust, Some(&"a".repeat(64))),
        Err(Fault::Conflict)
    );
    assert_eq!(f.call(Action::Sync, Some(&peer)), Err(Fault::Conflict));
    f.service.0.state.lock().unwrap().deadline = Some(Instant::now());
    assert_eq!(f.call(Action::Trust, Some(&peer)), Err(Fault::Expired));
    assert_eq!(f.view().peer, None);
    f.find();
    f.session.pause();
    f.session.poll(|_, _| unreachable!(), never);
    assert_eq!(f.call(Action::Trust, Some(&peer)), Err(Fault::Conflict));
    assert!(!f.view().trusted);
}

#[test]
fn mismatched_fingerprint_never_reads_a_profile() {
    let mut f = Fixture::new();
    let peer = f.pair();
    f.call(Action::Sync, Some(&peer)).unwrap();
    f.session.poll(|_, _| Ok(offer(4)), never);
    assert_eq!(f.view().state, Stage::Different);
    assert_eq!(f.call(Action::Sync, Some(&peer)), Err(Fault::Conflict));
    f.call(Action::Stop, Some(&peer)).unwrap();
    assert_eq!(f.view().state, Stage::Off);
}

#[test]
fn cancellation_expiry_and_gate_changes_drop_late_packets() {
    for mode in 0..7 {
        let mut f = Fixture::new();
        let peer = f.pair();
        f.call(Action::Sync, Some(&peer)).unwrap();
        let (tx, rx) = mpsc::channel();
        f.session.poll(
            |_, _| Ok(offer(3)),
            move |_, _| {
                tx.send(()).unwrap();
                Ok("never-send".into())
            },
        );
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        match mode {
            0 => {
                f.call(Action::Stop, Some(&peer)).unwrap();
            }
            1 => f.params.put_bool("IsOnroad", true).unwrap(),
            2 => f.params.put_bool(openpilot_ssikssik::USB, false).unwrap(),
            3 => f.attached.store(false, Ordering::Release),
            4 => f.session.pause(),
            5 => f.service.0.state.lock().unwrap().deadline = Some(Instant::now()),
            _ => f.params.remove(KEY).unwrap(),
        }
        f.session.poll(
            |_, _| panic!("late packet after cancellation {mode}"),
            never,
        );
        assert!(!f.session.preparing());
        assert_ne!(f.view().state, Stage::Sent);
        f.params.put_bool("IsOnroad", false).unwrap();
        f.params.put_bool(openpilot_ssikssik::USB, true).unwrap();
        f.attached.store(true, Ordering::Release);
        f.session
            .poll(|_, _| panic!("replayed stale request"), never);
    }
}

#[test]
fn legacy_configuration_and_unsolicited_capability_do_not_authorize_a_sync() {
    let mut f = Fixture::new();
    for data in [
        json!({"pair":true}),
        json!({"peer":"a".repeat(64),"retry":true}),
        json!({"rust_peer":"A".repeat(64)}),
    ] {
        f.params
            .put(KEY, &serde_json::to_vec(&data).unwrap())
            .unwrap();
        assert_eq!(f.view().state, Stage::Off);
        f.session.poll(|_, _| unreachable!(), never);
    }
    f.params.remove("IsOnroad").unwrap();
    assert_eq!(f.call(Action::Find, None), Err(Fault::Denied));
    f.params.put_bool("IsOnroad", false).unwrap();
    f.params.put_bool("IsOffroad", false).unwrap();
    assert_eq!(f.call(Action::Find, None), Err(Fault::Denied));
}

#[test]
fn a_find_request_cannot_be_converted_to_sync_by_a_changed_pin() {
    let mut f = Fixture::new();
    f.call(Action::Find, None).unwrap();
    let peer = Offer::parse(offer(3)).unwrap().fingerprint();
    f.params
        .put(
            KEY,
            &serde_json::to_vec(&json!({"rust_peer":peer})).unwrap(),
        )
        .unwrap();
    f.session
        .poll(|_, _| panic!("request must be discarded"), never);
}

#[test]
fn stop_and_wire_submission_have_one_order() {
    let mut f = Fixture::new();
    let peer = f.pair();
    f.call(Action::Sync, Some(&peer)).unwrap();
    let service = f.service.clone();
    f.session.poll(
        |_, job| {
            let permit = job.authorize().unwrap();
            assert!(service.0.state.try_lock().is_err());
            drop(permit);
            service
                .0
                .request(request(Action::Stop, Some(&peer)))
                .unwrap();
            assert!(job.authorize().is_none());
            Ok(offer(3))
        },
        never,
    );
    assert_eq!(f.view().state, Stage::Off);
}

#[test]
fn bad_offers_do_not_publish_unknown_fields_or_allow_trust() {
    let mut f = Fixture::new();
    for outcome in [
        Err(Stage::Upgrade),
        Ok(json!({"key":"private-marker","challenge":"12".repeat(16)})),
    ] {
        let stage = if outcome.is_err() {
            Stage::Upgrade
        } else {
            Stage::Failed
        };
        f.call(Action::Find, None).unwrap();
        f.session.poll(|_, _| outcome.clone(), never);
        let view = f.view();
        assert_eq!(view.state, stage);
        assert_eq!(view.peer, None);
        assert!(!serde_json::to_string(&view)
            .unwrap()
            .contains("private-marker"));
        assert_eq!(f.call(Action::Trust, None), Err(Fault::Conflict));
    }
}

#[test]
fn commands_delayed_across_a_session_boundary_are_not_executed() {
    let mut f = Fixture::new();
    let peer = f.pair();
    let issued = crate::now_ns();
    f.session.pause();
    std::thread::sleep(Duration::from_millis(1));
    f.session.poll(|_, _| unreachable!(), never);
    for stamp in [issued, 0, u64::MAX] {
        assert_eq!(
            f.service
                .0
                .dispatch(request(Action::Sync, Some(&peer)), stamp),
            Err(Fault::Expired)
        );
    }
    f.session.poll(|_, _| panic!("stale job"), never);
}

#[test]
fn only_an_explicit_boolean_queue_receipt_counts_as_sent() {
    for reply in [json!({"queued":"true"}), json!({"queued":1}), json!({})] {
        let mut f = Fixture::new();
        let peer = f.pair();
        f.call(Action::Sync, Some(&peer)).unwrap();
        f.session
            .poll(|_, _| Ok(offer(3)), |_, _| Ok("sealed-fixture".into()));
        for _ in 0..200 {
            f.session.poll(|_, _| Ok(reply.clone()), never);
            if !f.session.preparing() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(f.view().state, Stage::Busy);
        f.session.poll(|_, _| panic!("no retries"), never);
    }
}
