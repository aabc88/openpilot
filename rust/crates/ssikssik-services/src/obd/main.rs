//! On-road dongle poller. Data is for display/logging only.
mod bluez;
mod decode;
mod elm;
mod queue;
use bluez::{Dongle, Radio};
use decode::{schedule, Key, Readings};
use elm::{Elm, Link};
use openpilot_cereal::{
    car_capnp::{car_params, car_state},
    log_capnp::event,
};
use openpilot_messaging::runtime::{PubMaster, SubMaster};
use openpilot_params::Params;
use openpilot_ssikssik::peripherals::obd_ev;
use openpilot_ssikssik_services::{nanos, seconds, Result, Stop};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

fn profile(params: &Params) -> Result<Option<bool>> {
    let Some(raw) = params.get("CarParams")?.filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    let msg = capnp::serialize::read_message(raw.as_slice(), Default::default())?;
    let cp = msg.get_root::<car_params::Reader>()?;
    Ok(Some(obd_ev(
        cp.get_brand()?.to_str()? == "hyundai",
        cp.get_flags(),
    )))
}

fn parked(params: &Params, sm: &mut SubMaster) -> Result<bool> {
    // Do not use a cached enable flag for a destructive request.
    sm.update(Duration::ZERO)?;
    let topic = sm.state.topic("carState")?;
    let event::CarState(cs) = topic.event()?.which()? else {
        return Ok(false);
    };
    let cs = cs?;
    Ok(fs::read(params.directory().join("ObdBleDongle"))? == b"1"
        && topic.seen
        && topic.alive
        && topic.valid
        && nanos()
            .checked_sub(topic.log_mono_time)
            .is_some_and(|age| age <= 100_000_000)
        && cs.get_standstill()
        && cs.get_gear_shifter()? == car_state::GearShifter::Park)
}

struct Output {
    directory: std::path::PathBuf,
    pm: PubMaster,
    state: String,
    profile: &'static str,
    name: String,
    mac: String,
    readings: Readings,
    next: f64,
    count: u64,
    mark: (u64, f64),
    qps: f64,
    last_error: String,
}
impl Output {
    fn publish(&mut self, state: &str, force: bool) {
        self.state = state.into();
        let now = nanos();
        let time = now as f64 / 1e9;
        if !force && time < self.next {
            return;
        }
        self.next = (self.next + 1.).max(time + 0.5);
        let mut snap = self.readings.decode(now);
        snap["state"] = json!(state);
        snap["connected"] = json!(state == "polling");
        snap["profile"] = json!(self.profile);
        match self.readings.message(now, &snap) {
            Ok(msg) => {
                if let Err(e) = self.pm.send("obdData", &msg) {
                    eprintln!("obdd send: {e}");
                }
            }
            Err(e) => eprintln!("obdd encode: {e}"),
        }
        if time - self.mark.1 >= 5. {
            self.qps = (self.count - self.mark.0) as f64 / (time - self.mark.1);
            self.mark = (self.count, time);
        }
        snap["time"] = json!(SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64());
        snap["qps"] = json!((self.qps * 100.).round() / 100.);
        snap["lastError"] = json!(self.last_error);
        snap["dongle"] = json!(self.name);
        snap["mac"] = json!(self.mac);
        snap["dids"] = Value::Object(
            self.readings
                .latest
                .iter()
                .map(|(&(ecu, did), (bytes, t))| {
                    (
                        format!("{ecu:03X}:{did:04X}"),
                        json!([
                            hex::encode_upper(bytes),
                            (now.saturating_sub(*t) as f64 / 1e8).round() / 10.
                        ]),
                    )
                })
                .collect(),
        );
        if let Err(e) = queue::write(&self.directory, "live.json", &snap) {
            eprintln!("obdd live: {e}");
        }
    }
}
struct Poller {
    params: Params,
    sm: SubMaster,
    output: Output,
    failures: usize,
    last_ok: f64,
    extra: BTreeMap<Key, u64>,
}
impl Poller {
    fn read(&mut self, elm: &mut Elm<impl Link>, key: Key) -> Result<()> {
        let (ecu, did) = key;
        let cmd = if ecu == 0x7e0 && did >> 8 == 0xf4 {
            format!("01{:02X}", did & 255)
        } else {
            format!("22{did:04X}")
        };
        let raw = elm
            .request(ecu, &cmd, 2000, || false)?
            .ok_or("unexpected poll request")?;
        self.output.count += 1;
        if let Ok(data) = elm::parse(&raw, &cmd) {
            if !data.is_empty() {
                self.output.readings.record(key, data, nanos());
                self.last_ok = seconds();
                self.failures = 0;
            }
        }
        self.output.publish("polling", false);
        Ok(())
    }
    fn serve(&mut self, elm: Option<&mut Elm<Dongle<'_>>>) -> Result<()> {
        queue::serve(
            &self.output.directory,
            elm,
            &self.output.state,
            || parked(&self.params, &mut self.sm).unwrap_or(false),
            &mut self.output.count,
        )
    }
    fn enabled(&self, stop: &Stop) -> bool {
        !stop.requested() && self.params.get_bool("ObdBleDongle").unwrap_or(false)
    }
    fn session(&mut self, radio: &mut Radio, stop: &Stop, ev: bool) -> Result<()> {
        let mac = self.params.get("ObdBleAddress")?.unwrap_or_default();
        let mac = std::str::from_utf8(&mac)?.trim().to_ascii_uppercase();
        let link = radio.open(&mac, stop, |state| self.output.publish(state, false))?;
        self.output.name = link.name.clone();
        self.output.mac = link.mac.clone();
        let mut elm = Elm::init(link)?;
        let schedule = schedule(ev);
        let mut due = BTreeMap::new();
        self.output.profile = if ev { "ev" } else { "ice" };
        self.last_ok = seconds();
        self.output.publish("polling", false);
        while self.enabled(stop) {
            let start = Instant::now();
            for &(key, period) in &schedule {
                if !self.enabled(stop) {
                    return Ok(());
                }
                let now = seconds();
                if due.get(&key).is_some_and(|&next| now < next) {
                    continue;
                }
                due.insert(key, now + period as f64);
                self.read(&mut elm, key)?;
                self.serve(Some(&mut elm))?;
            }
            if let Some(keys) = queue::extra(&self.output.directory, &self.extra) {
                for key in keys {
                    if !self.enabled(stop) {
                        return Ok(());
                    }
                    self.extra.insert(key, nanos());
                    self.read(&mut elm, key)?;
                }
            }
            self.serve(Some(&mut elm))?;
            if seconds() - self.last_ok > 30. {
                return Err("no ECU reply".into());
            }
            stop.wait(Duration::from_secs(1).saturating_sub(start.elapsed()));
        }
        Ok(())
    }
}
fn main() -> Result<()> {
    let stop = Stop::install()?;
    let params = Params::for_runtime()?;
    if !params.get_bool("ObdBleDongle")? {
        return Ok(());
    }
    let live = Path::new("/TICI").is_file() && openpilot_ssikssik::peripherals::hardware_context();
    // Never consume the real web queue during a replay or an isolated probe.
    let scratch = (!live).then(tempfile::tempdir).transpose()?;
    let directory = scratch
        .as_ref()
        .map_or(Path::new(queue::DIR), |d| d.path())
        .to_owned();
    fs::create_dir_all(&directory)?;
    let output = Output {
        directory,
        pm: PubMaster::for_runtime(&["obdData"])?,
        state: "off".into(),
        profile: "",
        name: String::new(),
        mac: String::new(),
        readings: Readings::default(),
        next: f64::NEG_INFINITY,
        count: 0,
        mark: (0, seconds()),
        qps: 0.,
        last_error: String::new(),
    };
    let mut poller = Poller {
        params,
        sm: SubMaster::for_runtime(&["carState"], Default::default())?,
        output,
        failures: 0,
        last_ok: 0.,
        extra: BTreeMap::new(),
    };
    let mut radio = Radio::default();
    while poller.enabled(&stop) {
        let ev = match profile(&poller.params) {
            Ok(Some(ev)) if live => ev,
            _ => {
                poller.output.publish("waiting", false);
                poller.serve(None)?;
                stop.wait(Duration::from_secs(1));
                continue;
            }
        };
        if let Err(e) = poller.session(&mut radio, &stop, ev) {
            if !poller.enabled(&stop) {
                break;
            }
            poller.output.mac.clear();
            poller.output.last_error = e.to_string().chars().take(80).collect();
            let state = format!("error:{}", poller.output.last_error);
            let delay = [5, 10, 20, 40, 60][poller.failures.min(4)];
            poller.failures += 1;
            for i in 0..delay {
                if !poller.enabled(&stop) {
                    break;
                }
                poller.output.publish(&state, i == 0);
                poller.serve(None)?;
                stop.wait(Duration::from_secs(1));
            }
        }
    }
    Ok(())
}

#[test]
fn clear_requires_current_parked_state_and_uncached_opt_in() -> Result<()> {
    use car_state::GearShifter::{Drive, Park};
    let dir = tempfile::tempdir()?;
    let params = Params::open(dir.path(), "test")?;
    params.put_bool("ObdBleDongle", true)?;
    let mut sm = SubMaster::detached(&["carState"], Default::default())?;
    for (gear, stopped, age, valid, permit) in [
        (Drive, true, 0, true, false),
        (Park, false, 0, true, false),
        (Park, true, 101_000_000, true, false),
        (Park, true, 0, false, false),
        (Park, true, 0, true, true),
    ] {
        let mut msg = capnp::message::Builder::new_default();
        let mut root = msg.init_root::<event::Builder>();
        root.set_log_mono_time(nanos() - age);
        root.set_valid(valid);
        let mut car = root.init_car_state();
        car.set_gear_shifter(gear);
        car.set_standstill(stopped);
        sm.state
            .update(seconds(), &[capnp::serialize::write_message_to_words(&msg)])?;
        assert_eq!(parked(&params, &mut sm)?, permit);
    }
    assert!(params.get_bool("ObdBleDongle")?);
    fs::write(params.directory().join("ObdBleDongle"), b"0")?;
    assert!(!parked(&params, &mut sm)?);
    Ok(())
}
