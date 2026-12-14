//! UDS and Mode 01 decoding. Missing blocks retain their indices and NaNs.
use openpilot_cereal::log_capnp::event;
use openpilot_ssikssik::peripherals::stale_after;
use openpilot_ssikssik_services::Result;
use serde_json::{json, Value};
use std::collections::BTreeMap;
pub type Key = (u16, u16);
pub const TIRES: Key = (0x7a0, 0xc00b);
const CELLS: [u16; 6] = [0x102, 0x103, 0x104, 0x10a, 0x10b, 0x10c];
const DET: [u16; 2] = [0x135, 0x136];
pub fn schedule(ev: bool) -> Vec<(Key, u64)> {
    let mut list = vec![(TIRES, 10), ((0x7b3, 0x100), 10)];
    if ev {
        list.extend([
            ((0x7e3, 0xe001), 0),
            ((0x7e4, 0x101), 0),
            ((0x7e4, 0x105), 10),
        ]);
        list.extend(CELLS.into_iter().chain(DET).map(|did| ((0x7e4, did), 60)));
    } else {
        list.extend(
            [
                (12, 0),
                (4, 5),
                (5, 5),
                (15, 10),
                (47, 10),
                (66, 10),
                (70, 10),
            ]
            .map(|(pid, period)| ((0x7e0, 0xf400 | pid), period)),
        );
    }
    list
}
#[derive(Default)]
pub struct Readings {
    pub latest: BTreeMap<Key, (Vec<u8>, u64)>,
    pub raw: Vec<(Key, Vec<u8>, u64)>,
    pub tires_mono: u64,
}
fn word(b: &[u8], i: usize) -> f64 {
    f64::from(u16::from_be_bytes([b[i], b[i + 1]]))
}
fn signed(b: &[u8], i: usize) -> f64 {
    f64::from(i16::from_be_bytes([b[i], b[i + 1]]))
}
fn counter(b: &[u8], i: usize) -> f64 {
    f64::from(u32::from_be_bytes(b[i..i + 4].try_into().unwrap()))
}
fn temp(v: u8) -> f64 {
    f64::from(v as i8)
}
impl Readings {
    pub fn record(&mut self, key: Key, data: Vec<u8>, now: u64) {
        if key == TIRES && data.len() >= 21 {
            self.tires_mono = now;
        }
        self.latest.insert(key, (data.clone(), now));
        self.raw.push((key, data, now));
    }
    pub fn decode(&self, now: u64) -> Value {
        let periods = schedule(true)
            .into_iter()
            .chain(schedule(false))
            .collect::<BTreeMap<_, _>>();
        let get = |key| {
            let period = periods.get(&key).copied().unwrap_or(0);
            self.latest
                .get(&key)
                .filter(|(_, t)| {
                    now.checked_sub(*t)
                        .is_some_and(|dt| dt as f64 <= stale_after(period as f64) * 1e9)
                })
                .map_or(&[][..], |(b, _)| b.as_slice())
        };
        let mut v = json!({"tiresMonoTime":self.tires_mono});
        let b = get(TIRES);
        if b.len() >= 21 {
            v["tires"] =
                json!([4, 9, 14, 19]
                    .map(|i: usize| [f64::from(b[i]) / 5., f64::from(b[i + 1]) - 50.]));
        }
        let b = get((0x7b3, 0x100));
        if b.len() >= 7 {
            v["indoorTemp"] = json!(f64::from(b[5]) / 2. - 40.);
            v["outdoorTemp"] = json!(f64::from(b[6]) / 2. - 40.);
        }
        let b = get((0x7e3, 0xe001));
        if b.len() >= 26 {
            v["dcLinkVoltage"] = json!(f64::from(u16::from_le_bytes([b[6], b[7]])) * 0.02);
            v["motorTorque"] = json!(f64::from(i16::from_le_bytes([b[18], b[19]])) * 0.1);
            v["mcuTemp"] = json!(f64::from(u16::from_le_bytes([b[24], b[25]])) / 100.);
        }
        let mut temps = [f64::NAN; 16];
        let b = get((0x7e4, 0x101));
        if b.len() >= 59 {
            let volts = word(b, 12) / 10.;
            let amps = signed(b, 10) / 10.;
            v.as_object_mut().unwrap().extend(json!({
                "socBms":f64::from(b[4])/2.,"requestedChargeCurrent":word(b,7)/10.,
                "packCurrent":amps,"packVoltage":volts,"packPower":volts*amps/1000.,
                "battTempMax":temp(b[14]),"battTempMin":temp(b[15]),
                "cellVoltageMax":f64::from(b[23])/50.,"cellVoltageMaxNo":b[24],
                "cellVoltageMin":f64::from(b[25])/50.,"cellVoltageMinNo":b[26],
                "auxBatteryVoltage":f64::from(b[29])/10.,
                "cumChargeAh":counter(b,30)/10.,"cumDischargeAh":counter(b,34)/10.,
                "cumEnergyCharged":counter(b,38)/10.,"cumEnergyDischarged":counter(b,42)/10.,
                "operatingHours":counter(b,46)/3600.,"inverterCapVoltage":word(b,51),
                "motorRpmRear":signed(b,53),"motorRpmFront":signed(b,55),"isolationKohm":word(b,57)
            }).as_object().unwrap().clone());
            for i in 0..5 {
                temps[i] = temp(b[16 + i]);
            }
        }
        let b = get((0x7e4, 0x105));
        if b.len() >= 43 {
            v["availChargePower"] = json!(word(b, 16) / 100.);
            v["availDischargePower"] = json!(word(b, 18) / 100.);
            v["battHeaterTemp"] = json!(temp(b[23]));
            v["soh"] = json!(word(b, 25) / 10.);
            v["remainingEnergy"] = json!(word(b, 28) * 2. / 1000.);
            v["socDisplay"] = json!(f64::from(b[31]) / 2.);
            v["deteriorationMinCellNo"] = json!(b[27]);
            v["deteriorationMaxCellNo"] = json!(b[30]);
            for (i, j) in (9..16).chain(39..43).enumerate() {
                temps[i + 5] = temp(b[j]);
            }
        }
        if temps.iter().any(|v| v.is_finite()) {
            v["moduleTemps"] = json!(temps);
        }
        let mut cells = [f64::NAN; 192];
        for (block, did) in CELLS.into_iter().enumerate() {
            let b = get((0x7e4, did));
            if b.len() >= 36 {
                for j in 0..32 {
                    cells[block * 32 + j] = f64::from(b[4 + j]) / 50.;
                }
            }
        }
        if cells.iter().any(|v| v.is_finite()) {
            v["cellVoltages"] = json!(cells.as_slice());
        }
        let mut modules = [f64::NAN; 32];
        for (block, did) in DET.into_iter().enumerate() {
            let b = get((0x7e4, did));
            if b.len() >= 68 {
                for j in 0..16 {
                    modules[block * 16 + j] = word(b, 6 + 4 * j) / 10.;
                }
            }
        }
        if modules.iter().any(|v| v.is_finite()) {
            v["moduleDeterioration"] = json!(modules);
            v["deteriorationMin"] = json!(modules.into_iter().fold(f64::NAN, f64::min));
            v["deteriorationMax"] = json!(modules.into_iter().fold(f64::NAN, f64::max));
        }
        for (pid, name) in [
            (12, "engineRpm"),
            (4, "engineLoad"),
            (5, "coolantTemp"),
            (15, "intakeAirTemp"),
            (47, "fuelLevel"),
            (66, "controlModuleVoltage"),
            (70, "ambientAirTemp"),
        ] {
            let b = get((0x7e0, 0xf400 | pid));
            if b.is_empty() {
                continue;
            }
            v[name] = json!(match pid {
                12 | 66 if b.len() < 2 => continue,
                12 => word(b, 0) / 4.,
                66 => word(b, 0) / 1000.,
                4 | 47 => f64::from(b[0]) * 100. / 255.,
                _ => f64::from(b[0]) - 40.,
            });
        }
        v
    }
    pub fn message(&mut self, now: u64, snap: &Value) -> Result<Vec<u8>> {
        let mut message = capnp::message::Builder::new_default();
        let mut root = message.init_root::<event::Builder>();
        root.set_valid(true);
        root.set_log_mono_time(now);
        let mut o = root.init_obd_data();
        o.set_state(snap["state"].as_str().unwrap_or_default());
        o.set_connected(snap["connected"] == true);
        o.set_profile(snap["profile"].as_str().unwrap_or_default());
        o.set_tires_mono_time(self.tires_mono);
        let float = |v: &Value| v.as_f64().unwrap_or(f64::NAN) as f32;
        // The web snapshot uses JSON null/absent. Cereal must receive NaN even when nothing has arrived.
        o.set_soc_bms(float(&snap["socBms"]));
        o.set_soc_display(float(&snap["socDisplay"]));
        o.set_soh(float(&snap["soh"]));
        o.set_pack_voltage(float(&snap["packVoltage"]));
        o.set_pack_current(float(&snap["packCurrent"]));
        o.set_pack_power(float(&snap["packPower"]));
        o.set_batt_temp_max(float(&snap["battTempMax"]));
        o.set_batt_temp_min(float(&snap["battTempMin"]));
        o.set_batt_heater_temp(float(&snap["battHeaterTemp"]));
        if let Some(a) = snap["moduleTemps"].as_array() {
            let mut list = o.reborrow().init_module_temps(a.len() as u32);
            for (i, x) in a.iter().enumerate() {
                list.set(i as u32, float(x));
            }
        }
        o.set_avail_charge_power(float(&snap["availChargePower"]));
        o.set_avail_discharge_power(float(&snap["availDischargePower"]));
        o.set_cell_voltage_max(float(&snap["cellVoltageMax"]));
        o.set_cell_voltage_max_no(snap["cellVoltageMaxNo"].as_u64().unwrap_or(0) as u8);
        o.set_cell_voltage_min(float(&snap["cellVoltageMin"]));
        o.set_cell_voltage_min_no(snap["cellVoltageMinNo"].as_u64().unwrap_or(0) as u8);
        if let Some(a) = snap["cellVoltages"].as_array() {
            let mut list = o.reborrow().init_cell_voltages(a.len() as u32);
            for (i, x) in a.iter().enumerate() {
                list.set(i as u32, float(x));
            }
        }
        o.set_cum_energy_charged(float(&snap["cumEnergyCharged"]));
        o.set_cum_energy_discharged(float(&snap["cumEnergyDischarged"]));
        o.set_cum_charge_ah(float(&snap["cumChargeAh"]));
        o.set_cum_discharge_ah(float(&snap["cumDischargeAh"]));
        o.set_operating_hours(float(&snap["operatingHours"]));
        o.set_isolation_kohm(float(&snap["isolationKohm"]));
        o.set_aux_battery_voltage(float(&snap["auxBatteryVoltage"]));
        o.set_motor_rpm_front(float(&snap["motorRpmFront"]));
        o.set_motor_rpm_rear(float(&snap["motorRpmRear"]));
        o.set_motor_torque(float(&snap["motorTorque"]));
        o.set_dc_link_voltage(float(&snap["dcLinkVoltage"]));
        o.set_inverter_cap_voltage(float(&snap["inverterCapVoltage"]));
        o.set_mcu_temp(float(&snap["mcuTemp"]));
        o.set_remaining_energy(float(&snap["remainingEnergy"]));
        o.set_indoor_temp(float(&snap["indoorTemp"]));
        o.set_outdoor_temp(float(&snap["outdoorTemp"]));
        o.set_requested_charge_current(float(&snap["requestedChargeCurrent"]));
        if let Some(a) = snap["moduleDeterioration"].as_array() {
            let mut list = o.reborrow().init_module_deterioration(a.len() as u32);
            for (i, x) in a.iter().enumerate() {
                list.set(i as u32, float(x));
            }
        }
        o.set_deterioration_max(float(&snap["deteriorationMax"]));
        o.set_deterioration_max_cell_no(snap["deteriorationMaxCellNo"].as_u64().unwrap_or(0) as u8);
        o.set_deterioration_min(float(&snap["deteriorationMin"]));
        o.set_deterioration_min_cell_no(snap["deteriorationMinCellNo"].as_u64().unwrap_or(0) as u8);
        o.set_engine_rpm(float(&snap["engineRpm"]));
        o.set_coolant_temp(float(&snap["coolantTemp"]));
        o.set_engine_load(float(&snap["engineLoad"]));
        o.set_intake_air_temp(float(&snap["intakeAirTemp"]));
        o.set_fuel_level(float(&snap["fuelLevel"]));
        o.set_control_module_voltage(float(&snap["controlModuleVoltage"]));
        o.set_ambient_air_temp(float(&snap["ambientAirTemp"]));
        if let Some(values) = snap["tires"].as_array() {
            let mut tires = o.reborrow().init_tires(values.len() as u32);
            for (i, v) in values.iter().enumerate() {
                let mut tire = tires.reborrow().get(i as u32);
                tire.set_pressure_psi(float(&v[0]));
                tire.set_temperature_c(float(&v[1]));
            }
        }
        let mut raw = o.init_raw(self.raw.len().try_into()?);
        for (i, ((ecu, did), bytes, t)) in self.raw.drain(..).enumerate() {
            let mut item = raw.reborrow().get(i as u32);
            item.set_ecu(ecu);
            item.set_did(did);
            item.set_data(&bytes);
            item.set_mono_time(t);
        }
        Ok(capnp::serialize::write_message_to_words(&message))
    }
}
#[test]
fn expiry_missing_blocks_and_unknown_nan() {
    let mut r = Readings::default();
    r.record((0x7e0, 0xf40c), vec![0x12, 0x34], 1);
    r.record((0x7e4, 0x103), vec![203; 36], 1);
    r.record((0x7e4, 0x101), vec![0; 58], 1);
    let snap = r.decode(13_000_000_001);
    let bytes = r.message(13_000_000_001, &snap).unwrap();
    assert!(r.raw.is_empty());
    let reader = capnp::serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
    let event::ObdData(Ok(o)) = reader.get_root::<event::Reader>().unwrap().which().unwrap() else {
        panic!()
    };
    assert_eq!(o.get_raw().unwrap().len(), 3);
    assert_eq!(o.get_engine_rpm(), 1165.);
    assert!(o.get_soc_bms().is_nan());
    let cells = o.get_cell_voltages().unwrap();
    assert_eq!(cells.len(), 192);
    assert!(cells.get(31).is_nan());
    assert_eq!(cells.get(32), 4.06);
    assert!(r.decode(13_000_000_002)["engineRpm"].is_null());
    assert!(r.decode(190_000_000_002)["cellVoltages"].is_null());
}

#[test]
fn recorded_ioniq5_multiframe_replies() {
    // Same Ioniq 5 PE fixtures as obd/tests/test_decode.py, including a padded final frame.
    let mut r = Readings::default();
    for (key,req,reply) in [
        (TIRES,"22C00B","024 0:62C00BFFFFFF 1:F8AE52010000AD 2:52010000C14F01 3:0000BF4F010000 4:FF9EB09EB09EB0 5:9EB0AAAAAAAAAA"),
        ((0x7e4,0x101),"220101",concat!("03E 0:620101EFFBE7 1:EFB70000000000 2:000E1E901D1D1D 3:1D1D1D1D0049CB 4:B2CB0D00008600 ",
                                      "5:007ECA00007DA5 6:00005FB400005C 7:FA00518D450003 8:0C000000000BB8"))
    ]{
        r.record(key,super::elm::parse(reply,req).unwrap(),1);
    }
    let sample = r.decode(1);
    assert_eq!(sample["socBms"], 91.5);
    assert_eq!(sample["packVoltage"], 782.4);
    assert_eq!(sample["packCurrent"], 1.4);
    assert_eq!(
        sample["tires"],
        json!([[34.8, 32.], [34.6, 32.], [38.6, 29.], [38.2, 29.]])
    );
    assert_eq!(r.latest[&TIRES].0.len(), 33);
}
