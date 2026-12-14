//! Shared web and dongle contract. No device access.
use serde_json::{json, Value};

pub const DIR: &str = "/dev/shm/obd_diag";
pub const CLEAR: &str = "14FFFFFF";
pub const ECUS: &[(u16, &str, &str)] = &[
    (0x7e0, "ECM", "엔진 제어 (내연기관·하이브리드)"),
    (0x7e2, "VCU", "차량 제어"),
    (0x7e3, "MCU", "구동 모터 · 인버터"),
    (0x7e4, "BMS", "고전압 배터리"),
    (0x7e5, "ICCU", "충전기 · 저전압 변환"),
    (0x7e6, "SCU", "전자식 변속"),
    (0x7a0, "BDC", "바디 · 타이어 압력"),
    (0x7b3, "HVAC", "에어컨 · 히터"),
    (0x7c4, "SVM", "카메라 · 서라운드 뷰"),
    (0x7c6, "CLU", "계기반"),
    (0x7d0, "FR_RDR", "전방 레이더"),
    (0x7d1, "ESC", "ABS · 자세 제어"),
    (0x7d2, "SRS", "에어백"),
    (0x7d4, "MDPS", "전동 조향"),
    (0x730, "ADAS", "주행 보조 제어기"),
];

pub fn allowed(ecu: u16, cmd: &str) -> bool {
    ECUS.iter().any(|entry| entry.0 == ecu)
        && cmd
            .as_bytes()
            .iter()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
        && (cmd == CLEAR
            || (cmd.starts_with("22") && cmd.len() == 6)
            || (cmd.starts_with("19") && (4..=14).contains(&cmd.len()) && cmd.len() % 2 == 0)
            || (cmd.starts_with("01") && cmd.len() == 4))
}

pub fn watched(ecu: u16) -> &'static [u16] {
    match ecu {
        0x7e4 => &[
            0x101, 0x102, 0x103, 0x104, 0x105, 0x106, 0x107, 0x108, 0x10a, 0x10b, 0x10c, 0x111,
            0x114, 0x130, 0x131, 0x132, 0x133, 0x134, 0x135, 0x136, 0x137, 0x138, 0x1f2,
        ],
        0x7d0 => &[
            0x121, 0x123, 0x125, 0x126, 0x127, 0x128, 0x129, 0x131, 0x171,
        ],
        0x7b3 => &[0x100, 0x101, 0x102, 0x103, 0x1a0, 0x1a1, 0x1a2, 0x1a3],
        0x7c6 => &[0x100, 0x101, 0x102, 0x103, 0x10a, 0x110, 0x1a0],
        0x7d1 => &[0x100, 0x104, 0x105, 0x106, 0x109],
        0x7c4 => &[0x100, 0x101, 0x102, 0x103],
        0x7d4 => &[0x101, 0x102, 0x112],
        0x7d2 => &[0x149, 0x1d0],
        0x7e6 => &[0x1a0],
        0x7e3 => &[0xe001],
        0x7e5 => &[0xe011],
        0x7a0 => &[0xc00b],
        _ => &[],
    }
}

pub type Key = (u16, u16);
pub const TIRES: Key = (0x7a0, 0xc00b);
pub const CELLS: [u16; 6] = [0x102, 0x103, 0x104, 0x10a, 0x10b, 0x10c];
pub const DET: [u16; 2] = [0x135, 0x136];
pub fn word(b: &[u8], i: usize) -> f64 {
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

/// A single positive 0x22 reply. Keep each module and cell block local to
/// this DID. Only the streaming decoder combines them into a full pack.
pub fn did_data(key: Key, b: &[u8]) -> Value {
    let mut v = json!({});
    match key {
        TIRES if b.len() >= 21 => {
            v["tires"] =
                json!([4, 9, 14, 19]
                    .map(|i: usize| [f64::from(b[i]) / 5., f64::from(b[i + 1]) - 50.]));
        }
        (0x7b3, 0x100) if b.len() >= 7 => {
            v["indoorTemp"] = json!(f64::from(b[5]) / 2. - 40.);
            v["outdoorTemp"] = json!(f64::from(b[6]) / 2. - 40.);
        }
        (0x7e3, 0xe001) if b.len() >= 26 => {
            v["dcLinkVoltage"] = json!(f64::from(u16::from_le_bytes([b[6], b[7]])) * 0.02);
            v["motorTorque"] = json!(f64::from(i16::from_le_bytes([b[18], b[19]])) * 0.1);
            v["mcuTemp"] = json!(f64::from(u16::from_le_bytes([b[24], b[25]])) / 100.);
        }
        (0x7e4, 0x101) if b.len() >= 59 => {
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
            v["moduleTemps"] = json!(b[16..21].iter().copied().map(temp).collect::<Vec<_>>());
        }
        (0x7e4, 0x105) if b.len() >= 43 => {
            v["availChargePower"] = json!(word(b, 16) / 100.);
            v["availDischargePower"] = json!(word(b, 18) / 100.);
            v["battHeaterTemp"] = json!(temp(b[23]));
            v["soh"] = json!(word(b, 25) / 10.);
            v["remainingEnergy"] = json!(word(b, 28) * 2. / 1000.);
            v["socDisplay"] = json!(f64::from(b[31]) / 2.);
            v["deteriorationMinCellNo"] = json!(b[27]);
            v["deteriorationMaxCellNo"] = json!(b[30]);
            v["moduleTempsHigh"] = json!((9..16)
                .chain(39..43)
                .map(|i| temp(b[i]))
                .collect::<Vec<_>>());
        }

        TIRES => v["tires"] = json!([]),
        (0x7e4, did) if CELLS.contains(&did) => {
            let cells = b
                .get(4..36)
                .unwrap_or_default()
                .iter()
                .map(|&x| f64::from(x) / 50.)
                .collect::<Vec<_>>();
            v["cellVoltages"] = json!(cells);
        }
        (0x7e5, 0xe011) if b.len() > 20 => v["auxBatterySoc"] = json!(b[20]),
        (0x7e4, 0x101 | 0x105) | (0x7e3, 0xe001) | (0x7b3, 0x100) => (),
        _ => return Value::Null,
    }
    v
}

#[cfg(feature = "peripheral-input")]
pub fn parked(topic: &openpilot_messaging::state::Topic, now: u64) -> bool {
    use openpilot_cereal::{car_capnp::car_state::GearShifter, log_capnp::event};
    if !topic.seen
        || !topic.alive
        || !topic.valid
        || !now
            .checked_sub(topic.log_mono_time)
            .is_some_and(|age| age <= 100_000_000)
    {
        return false;
    }
    matches!(topic.event().ok().and_then(|e| e.which().ok()), Some(event::CarState(Ok(cs))) if cs.get_standstill() && cs.get_gear_shifter() == Ok(GearShifter::Park))
}
