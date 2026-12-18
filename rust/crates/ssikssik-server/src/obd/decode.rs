//! Web representations of diagnostic payloads, matching ssikssik/obd/diag.py.
use openpilot_ssikssik::obd::{did_data, watched, ECUS};
use serde_json::{json, Value};

const IDENT: &[(u16, &str)] = &[
    (0xf180, "부트 SW 식별"),
    (0xf181, "앱 SW 식별"),
    (0xf182, "앱 데이터 식별"),
    (0xf186, "현재 진단 세션"),
    (0xf187, "부품번호"),
    (0xf188, "ECU SW 번호"),
    (0xf189, "ECU SW 버전"),
    (0xf18a, "공급사"),
    (0xf18b, "제조일"),
    (0xf18c, "시리얼 번호"),
    (0xf190, "차대번호"),
    (0xf191, "ECU HW 번호"),
    (0xf192, "공급사 HW 번호"),
    (0xf193, "공급사 HW 버전"),
    (0xf194, "공급사 SW 번호"),
    (0xf195, "공급사 SW 버전"),
    (0xf197, "시스템 이름"),
    (0xf199, "프로그래밍 날짜"),
    (0xf19d, "장착 날짜"),
    (0xf19e, "ODX 파일"),
];
const STATUS: &[(u8, &str)] = &[
    (0x01, "지금 고장"),
    (0x02, "이번 운행 중 고장"),
    (0x04, "대기(미확정)"),
    (0x08, "확정"),
    (0x10, "지운 뒤 아직 검사 안 함"),
    (0x20, "지운 뒤 고장 있었음"),
    (0x40, "이번 운행 중 검사 안 함"),
    (0x80, "경고등 요청"),
];

pub fn meta() -> Value {
    let ecus: Vec<_> = ECUS
        .iter()
        .map(|&(ecu, name, desc)| {
            let dids: Vec<_> = watched(ecu)
                .iter()
                .map(|did| format!("{did:04X}"))
                .collect();
            json!({"ecu":format!("{ecu:03X}"),"name":name,"desc":desc,"dids":dids,"clear":true})
        })
        .collect();
    let ident: Value = IDENT
        .iter()
        .map(|(id, name)| (format!("{id:04X}"), json!(name)))
        .collect();
    json!({"ecus":ecus, "ident":ident, "quickIdent":["F187","F189","F18B","F190","F191"], "mode01Ecu":"7E3"})
}

fn dtcs(data: &[u8]) -> Value {
    let mut records = Vec::new();
    for rec in data.get(1..).unwrap_or_default().chunks_exact(4) {
        if rec[..3] == [0; 3] {
            continue;
        }
        let [a, b, ftb, status] = [rec[0], rec[1], rec[2], rec[3]];
        let family = char::from(b"PCBU"[usize::from(a >> 6)]);
        let flags: Vec<_> = STATUS
            .iter()
            .filter_map(|&(bit, label)| (status & bit != 0).then_some(label))
            .collect();
        records.push(json!({
            "code":format!("{family}{:02X}{b:02X}",a & 0x3f),
            "ftb":format!("{ftb:02X}"), "raw":hex::encode_upper(&rec[..3]),
            "status":format!("{status:02X}"), "flags":flags
        }));
    }
    json!({"dtcs":records})
}

fn ident_text(did: u16, b: &[u8]) -> String {
    let hex = hex::encode_upper(b);
    let pad = |c: &u8| matches!(c, 0 | 0xff | b' ');
    let start = b.iter().position(|c| !pad(c)).unwrap_or(b.len());
    let end = b.iter().rposition(|c| !pad(c)).map_or(start, |i| i + 1);
    let bytes = &b[start..end];
    let text = if !bytes.is_empty() && bytes.iter().all(|c| (32..127).contains(c)) {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        hex.clone()
    };
    match did {
        0xf190
            if text.len() != 17
                || text.bytes().any(|c| {
                    !(c.is_ascii_digit() || c.is_ascii_uppercase())
                        || matches!(c, b'I' | b'O' | b'Q')
                })
                || text.bytes().all(|c| c == text.as_bytes()[0]) =>
        {
            "유효한 17자리 VIN 아님".into()
        }
        0xf186 if !b.is_empty() => match b[0] {
            1 => "기본".into(),
            2 => "프로그래밍".into(),
            3 => "확장".into(),
            4 => "안전 시스템".into(),
            value => format!("{value:02X}"),
        },
        0xf18b | 0xf199 | 0xf19d if hex.bytes().all(|c| c.is_ascii_digit()) => match hex.len() {
            6 => format!("20{}-{}-{}", &hex[..2], &hex[2..4], &hex[4..]),
            8 => format!("{}-{}-{}", &hex[..4], &hex[4..6], &hex[6..]),
            _ => text,
        },
        _ => text,
    }
}

fn mode01(pid: u16, b: &[u8]) -> Option<Value> {
    if pid.is_multiple_of(32) {
        let mut supported = Vec::new();
        for (i, byte) in b.iter().take(4).enumerate() {
            for bit in 0..8 {
                if byte & (0x80 >> bit) != 0 {
                    supported.push(usize::from(pid) + i * 8 + bit + 1);
                }
            }
        }
        return Some(json!({"supported":supported}));
    }
    let a = f64::from(*b.first()?);
    let word = || Some(f64::from(u16::from_be_bytes([b[0], *b.get(1)?])));
    let percent = |v: f64| (v * 1000. / 255.).round_ties_even() / 10.;
    let (name, unit, value) = match pid {
        0x0c => ("엔진 회전수", "rpm", word()? / 4.),
        0x04 => ("계산 부하", "%", percent(a)),
        0x05 => ("냉각수 온도", "°C", a - 40.),
        0x0d => ("차속", "km/h", a),
        0x0f => ("흡기 온도", "°C", a - 40.),
        0x11 => ("스로틀 위치", "%", percent(a)),
        0x1c => ("OBD 규격", "", a),
        0x1f => ("시동 후 시간", "s", word()?),
        0x21 => ("경고등 켜진 뒤 주행거리", "km", word()?),
        0x2f => ("연료 잔량", "%", percent(a)),
        0x30 => ("코드 지운 뒤 워밍업 횟수", "", a),
        0x31 => ("코드 지운 뒤 주행거리", "km", word()?),
        0x33 => ("대기압", "kPa", a),
        0x42 => (
            "제어 모듈 전압",
            "V",
            format!("{:.2}", word()? / 1000.).parse::<f64>().ok()?,
        ),
        0x43 => ("절대 부하", "%", percent(word()?)),
        0x45 => ("상대 스로틀 위치", "%", percent(a)),
        0x46 => ("외기 온도", "°C", a - 40.),
        0x49 => ("가속 페달 위치 D", "%", percent(a)),
        0x4a => ("가속 페달 위치 E", "%", percent(a)),
        0x4d => ("경고등 켜진 시간", "min", word()?),
        0x4e => ("코드 지운 뒤 시간", "min", word()?),
        0x51 => ("연료 종류", "", a),
        0x5a => ("상대 가속 페달 위치", "%", percent(a)),
        0x5b => ("하이브리드 배터리 잔량", "%", percent(a)),
        0x61 => ("운전자 요구 토크", "%", a - 125.),
        0x62 => ("실제 토크", "%", a - 125.),
        0x63 => ("기준 토크", "N·m", word()?),
        0xa6 => (
            "총 주행거리",
            "km",
            f64::from(
                b.iter()
                    .take(4)
                    .fold(0_u32, |n, &v| (n << 8) | u32::from(v)),
            ) / 10.,
        ),
        _ => return None,
    };
    Some(json!({"name":name,"unit":unit,"value":value}))
}

pub fn payload(ecu: u16, req: &str, b: &[u8]) -> Value {
    if req.starts_with("1902") {
        return dtcs(b);
    }
    if let Some(Ok(pid)) = req.strip_prefix("01").map(|s| u16::from_str_radix(s, 16)) {
        return mode01(pid, b).unwrap_or_default();
    }
    if let Some(Ok(did)) = req.strip_prefix("22").map(|s| u16::from_str_radix(s, 16)) {
        if let Some((_, name)) = IDENT.iter().find(|entry| entry.0 == did) {
            return json!({"name":name,"value":ident_text(did,b)});
        }
        return did_data((ecu, did), b);
    }
    Value::Null
}
