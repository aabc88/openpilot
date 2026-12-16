//! The allowlist is enforced at the dongle boundary, including web queue traffic.
use openpilot_ssikssik_services::Result;
use std::time::Duration;

pub use openpilot_ssikssik::obd::{allowed, watched, CLEAR};
pub trait Link {
    fn drain(&mut self) -> Result<()> {
        Ok(())
    }
    fn cmd(&mut self, command: &str, wait: Duration) -> Result<String>;
}
pub struct Elm<L> {
    pub link: L,
    header: Option<u16>,
}
fn is_hex_data_token(token: &str) -> bool {
    let (head, tail) = match token.split_once(':') {
        Some((head, tail)) => (head, Some(tail)),
        None => (token, None),
    };
    !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_hexdigit())
        && tail.is_none_or(|t| t.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn acknowledged(reply: &str, command: &str) -> bool {
    // Allow the current command echo, ELM progress, and a late hex data reply from the previous
    // query in front of the OK (GV80 12-16: '410098188013 OK'); never a negative or mismatched ack.
    let s = reply.trim().to_ascii_uppercase();
    let cmd = command.to_ascii_uppercase();
    let rest = s.strip_prefix(&cmd).map(str::trim_start).unwrap_or(&s);
    let mut tokens = rest.split_whitespace();
    if tokens.next_back() != Some("OK") {
        return false;
    }
    tokens.all(|token| token == "SEARCHING..." || is_hex_data_token(token))
}
impl<L: Link> Elm<L> {
    pub fn init(mut link: L) -> Result<Self> {
        let mut reply = String::new();
        for cmd in ["ATZ", "ATE0", "ATL0", "ATS0", "ATH0", "ATSP6", "ATCAF1"] {
            reply = link.cmd(cmd, Duration::from_secs(3))?;
        }
        if !reply.contains("OK") {
            return Err(format!("ELM327 init: {reply}").into());
        }
        Ok(Self { link, header: None })
    }
    // Ok(None) is a policy refusal. A link error invalidates this connection.
    pub fn request(
        &mut self,
        ecu: u16,
        cmd: &str,
        wait: u64,
        mut parked: impl FnMut() -> bool,
    ) -> Result<Option<String>> {
        if !allowed(ecu, cmd) || (cmd == CLEAR && !parked()) {
            return Ok(None);
        }
        if self.header != Some(ecu) {
            self.header = None;
            for c in [format!("ATSH{ecu:03X}"), format!("ATCRA{:03X}", ecu + 8)] {
                let reply = self.link.cmd(&c, Duration::from_secs(2))?;
                if !acknowledged(&reply, &c) {
                    return Err(format!("진단 대상 설정 실패 {c} reply={reply:.80}").into());
                }
            }
            self.header = Some(ecu);
        }
        if cmd == CLEAR {
            // Both the header exchange and draining old notifications can block.
            self.link.drain()?;
            if !parked() {
                return Ok(None);
            }
        }
        let wait = Duration::from_millis(wait);
        let mut reply = self.link.cmd(cmd, wait)?;
        if cmd != CLEAR
            && reply
                .replace(' ', "")
                .to_ascii_uppercase()
                .contains("CANERROR")
        {
            reply = self.link.cmd(cmd, wait)?;
        }
        Ok(Some(reply))
    }
}

fn frame_prefix_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let hex_len = bytes.iter().take_while(|b| b.is_ascii_hexdigit()).count();
    (hex_len > 0 && bytes.get(hex_len) == Some(&b':')).then_some(hex_len + 1)
}

fn strip_frame_prefixes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    if let Some(skip) = frame_prefix_len(input) {
        pos = skip;
    }
    while let Some(ch) = input[pos..].chars().next() {
        let next = pos + ch.len_utf8();
        if ch.is_whitespace() {
            if let Some(skip) = frame_prefix_len(&input[next..]) {
                pos = next + skip;
                continue;
            }
        }
        out.push(ch);
        pos = next;
    }
    out
}

fn extract_hex_pairs(body: &str) -> String {
    let mut hx = String::new();
    let mut pending: Option<u8> = None;
    for b in body.bytes() {
        if b == b' ' {
            continue;
        }
        if b.is_ascii_hexdigit() {
            let upper = b.to_ascii_uppercase();
            if let Some(first) = pending.take() {
                hx.push(first as char);
                hx.push(upper as char);
            } else {
                pending = Some(upper);
            }
        } else {
            pending = None;
        }
    }
    hx
}

pub fn parse(resp: &str, req: &str) -> std::result::Result<Vec<u8>, String> {
    let s = resp.trim();
    let (length, after_len) = {
        let mut chars = s.char_indices();
        let hex3 = (0..3).all(|_| chars.next().is_some_and(|(_, c)| c.is_ascii_hexdigit()));
        match (hex3, chars.next()) {
            (true, Some((idx, c))) if c.is_whitespace() => (
                usize::from_str_radix(&s[..3], 16).ok(),
                &s[idx + c.len_utf8()..],
            ),
            _ => (None, s),
        }
    };
    let body = strip_frame_prefixes(after_len);
    let hx = extract_hex_pairs(&body);
    let mut echo_bytes = hex::decode(req).map_err(|_| "요청 형식 오류")?;
    let sid = *echo_bytes.first().ok_or("요청 형식 오류")?;
    echo_bytes.truncate(match sid {
        0x22 => 3,
        0x19 | 1 => 2,
        0x14 => 1,
        _ => return Err("허용되지 않는 요청".into()),
    });
    echo_bytes[0] += 0x40;
    let echo = hex::encode_upper(&echo_bytes);
    if let Some(i) = hx.find(&echo) {
        let rest = &hx[i + echo.len()..];
        let even_len = rest.len() / 2 * 2;
        let mut data = hex::decode(&rest[..even_len]).map_err(|_| "응답 길이 부족")?;
        if let Some(total) = length {
            let size = total.checked_sub(echo.len() / 2).ok_or("응답 길이 부족")?;
            if size > data.len() {
                return Err("응답 길이 부족".into());
            }
            data.truncate(size);
        }
        if req == "1902FF" && (data.is_empty() || (data.len() - 1) % 4 != 0) {
            return Err("불완전한 고장코드 목록".into());
        }
        return Ok(data);
    }
    let neg_prefix = format!("7F{sid:02X}");
    if let Some(pos) = hx.find(&neg_prefix) {
        if let Some(code_hex) = hx.get(pos + 4..pos + 6) {
            if let Ok(code) = u8::from_str_radix(code_hex, 16) {
                return Err(format!("거부 {code:02X}: {}", nrc(code)));
            }
        }
    }
    if s.to_ascii_uppercase().contains("NO DATA") || hx.is_empty() {
        return Err("응답 없음".into());
    }
    Err(format!("알 수 없는 응답: {s:.60}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Fake {
        sent: Vec<String>,
        bad: bool,
    }
    impl Link for Fake {
        fn cmd(&mut self, c: &str, _: Duration) -> Result<String> {
            self.sent.push(c.to_owned());
            Ok(if self.bad && c.starts_with("ATCRA") {
                "? OK".into()
            } else if c.starts_with("AT") {
                format!("{c} SEARCHING... OK")
            } else {
                "CAN ERROR".into()
            })
        }
    }
    #[test]
    fn reject_before_headers_and_recheck_after() {
        let mut e = Elm::init(Fake::default()).unwrap();
        for cmd in ["2E0101", "1101", "220100\r", "190", "010c", "3101", CLEAR] {
            assert!(e.request(0x7e4, cmd, 1, || false).unwrap().is_none());
        }
        assert_eq!(e.link.sent.len(), 7);
        let mut checks = [true, false].into_iter();
        assert!(e
            .request(0x7e4, CLEAR, 1, || checks.next().unwrap())
            .unwrap()
            .is_none());
        assert_eq!(&e.link.sent[7..], ["ATSH7E4", "ATCRA7EC"]);
        e.request(0x7e4, CLEAR, 1, || true).unwrap();
        assert_eq!(&e.link.sent[9..], [CLEAR]);
        e.request(0x7e4, "220101", 1, || false).unwrap();
        assert_eq!(&e.link.sent[10..], ["220101", "220101"]);
        e.link.bad = true;
        assert!(e.request(0x7a0, "22C00B", 1, || false).is_err());
        assert_eq!(e.header, None);
        assert_eq!(e.link.sent.last().unwrap(), "ATCRA7A8");
    }
    #[test]
    fn truncated_backup_and_negative_responses() {
        assert!(parse("5902", "1902FF").is_err());
        assert!(parse("008 0:5902ABCD", "1902FF").is_err());
        assert_eq!(parse("41 0C 01 02", "010C").unwrap(), [1, 2]);
        assert!(parse("7F2278", "220101")
            .unwrap_err()
            .starts_with("거부 78"));
        assert!(parse("NO DATA", "220101").is_err());
    }
    #[test]
    fn header_setup_accepts_late_hex_data_before_ok_and_rejects_refusals() {
        for reply in [
            "OK",
            "ATCRA7A8 OK",
            "ATCRA7A8 SEARCHING... OK",
            "410098188013 OK",
            "41 00 98 18 80 13 OK",
            "024 0:62C00BFFFFFF OK",
            "ATCRA7A8 024 0:62C00BFFFFFF SEARCHING... OK",
            "024\r\n0:62C00BFFFFFF\r\nOK\r\n",
        ] {
            assert!(
                acknowledged(reply, "ATCRA7A8"),
                "expected ack to accept {reply:?}"
            );
        }
        for cmd in ["ATSH7A0", "ATCRA7A8"] {
            for reply in [
                "?",
                "? OK",
                "NOT OK",
                "BROKEN",
                "OK ERROR",
                "ATSH7E4 OK",
                "NO DATA",
                "CAN ERROR",
                "NO DATA OK",
                "0:1:2 OK",
                ":1234 OK",
                "SEARCHING...OK",
                "",
            ] {
                assert!(
                    !acknowledged(reply, cmd),
                    "expected ack to reject {reply:?} for {cmd}"
                );
            }
        }
    }
    #[test]
    fn elm_request_accepts_late_data_before_atcra_ok() {
        struct LateDataLink {
            reply: &'static str,
            sent: Vec<String>,
        }
        impl Link for LateDataLink {
            fn cmd(&mut self, c: &str, _: Duration) -> Result<String> {
                self.sent.push(c.to_owned());
                Ok(if c.starts_with("ATCRA") {
                    self.reply.to_owned()
                } else if c.starts_with("AT") {
                    "OK".to_owned()
                } else {
                    "62 C0 0B 01 02".to_owned()
                })
            }
        }
        for reply in [
            "410098188013 OK",
            "41 00 98 18 80 13 OK",
            "024 0:62C00BFFFFFF OK",
        ] {
            let mut elm = Elm::init(LateDataLink {
                reply,
                sent: Vec::new(),
            })
            .unwrap();
            let raw = elm.request(0x7a0, "22C00B", 1, || false).unwrap().unwrap();
            assert_eq!(parse(&raw, "22C00B").unwrap(), [1, 2]);
            assert_eq!(elm.header, Some(0x7a0));
        }
    }
    #[test]
    fn parse_no_data_case_insensitive_and_with_stray_hex() {
        for reply in [
            "NO DATA",
            "no data",
            "  No Data  ",
            "4100 NO DATA",
            "SEARCHING... 41 00 NO DATA",
            "410098188013\r\nNO DATA",
            "",
            "   ",
            "???",
        ] {
            assert_eq!(
                parse(reply, "220101").unwrap_err(),
                "응답 없음",
                "reply={reply:?}"
            );
        }
        assert_eq!(
            parse("CAN ERROR", "220101").unwrap_err(),
            "알 수 없는 응답: CAN ERROR"
        );
        assert_eq!(
            parse("  410098188013  ", "220101").unwrap_err(),
            "알 수 없는 응답: 410098188013"
        );
    }
    #[test]
    fn parse_extracts_even_hex_pairs_and_handles_odd_noise_and_multiframe() {
        assert_eq!(parse("62 01 01 0A B", "220101").unwrap(), [0x0a]);
        assert_eq!(parse("A\r\n6201010203", "220101").unwrap(), [0x02, 0x03]);
        assert_eq!(parse("F6201010506", "220101").unwrap(), [0x05]);
        assert_eq!(
            parse("SEARCHING... 62 01 01 DE AD", "220101").unwrap(),
            [0xde, 0xad]
        );
        assert_eq!(parse("54", CLEAR).unwrap(), Vec::<u8>::new());
        assert_eq!(parse("54A", CLEAR).unwrap(), Vec::<u8>::new());
        assert_eq!(
            parse("7F2222 NO DATA", "220101").unwrap_err(),
            "거부 22: 지금 조건에서는 안 됨"
        );
        assert_eq!(
            parse("00B 0:5902FFC10100 1:2FD18A0108AAAA", "1902FF").unwrap(),
            [0xff, 0xc1, 0x01, 0x00, 0x2f, 0xd1, 0x8a, 0x01, 0x08]
        );
    }
}
fn nrc(code: u8) -> &'static str {
    match code {
        0x10 => "일반 거부",
        0x11 => "지원하지 않는 서비스",
        0x12 => "지원하지 않는 하위 기능",
        0x13 => "요청 길이/형식 오류",
        0x14 => "응답이 너무 김",
        0x21 => "바쁨 - 다시 시도",
        0x22 => "지금 조건에서는 안 됨",
        0x24 => "요청 순서 오류",
        0x31 => "범위 밖 요청",
        0x33 => "보안 접근 필요",
        0x72 => "기록 실패",
        0x78 => "처리 중 (응답 대기)",
        0x7e => "이 세션에서 지원 안 함 (하위 기능)",
        0x7f => "이 세션에서 지원 안 함",
        0x81 => "회전수 너무 높음",
        0x83 => "엔진/모터 작동 중",
        0x88 => "차속 너무 높음",
        0x8f => "브레이크 스위치 미작동",
        0x90 => "변속 레버가 P/N 아님",
        _ => "알 수 없음",
    }
}
