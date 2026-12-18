//! Binary framing and GM CAN batch packing for `/ws/viz` and `/ws/viz_can`.
use super::{MAX_FRAMES, VERSION};
use capnp::message::ReaderOptions;
use openpilot_cereal::log_capnp::event;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanFrame {
    pub address: u32,
    pub dat: Vec<u8>,
    pub src: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanBatch {
    pub log_mono_time: u64,
    pub frames: Vec<CanFrame>,
}

/// GM-specific CAN frames needed by the live view that are not carried in any cereal service.
pub fn is_wanted(bus: u8, address: u32) -> bool {
    match bus {
        // bus 0: high beam, lamps, outside air temperature, gear
        0 => matches!(address, 0x140 | 0x142 | 0x1F5 | 0x3FC),
        // bus 1 (object/camera): lane info 0x350-0x356, camera objects 0x420-0x42C / 0x440-0x44C,
        // radar 0x460-0x47F, LHT 0x135
        1 => {
            address == 0x135
                || (0x350..=0x356).contains(&address)
                || (0x420..=0x42C).contains(&address)
                || (0x440..=0x44C).contains(&address)
                || (0x460..=0x47F).contains(&address)
        }
        // bus 2: ACC time gap / distance
        2 => address == 0x510,
        _ => false,
    }
}

pub fn age_ms(now_ns: u64, log_mono_ns: u64) -> u16 {
    let diff_ms = now_ns.saturating_sub(log_mono_ns) / 1_000_000;
    u16::try_from(diff_ms).unwrap_or(u16::MAX)
}

/// Prefix a payload with `[len(name)][name utf-8][payload]`, matching `/ws/raw_multiplex`.
pub fn mux(name: &str, payload: &[u8]) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    let mut out = Vec::with_capacity(1 + name_bytes.len() + payload.len());
    out.push(u8::try_from(name_bytes.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(payload);
    out
}

struct BatchBuilder {
    buf: Vec<u8>,
    count: usize,
}

impl BatchBuilder {
    fn new() -> Self {
        let mut buf = Vec::with_capacity(5 + 14 * 32);
        buf.extend_from_slice(b"VC");
        buf.push(VERSION);
        buf.extend_from_slice(&0_u16.to_le_bytes());
        Self { buf, count: 0 }
    }

    fn is_full(&self) -> bool {
        self.count >= MAX_FRAMES
    }

    fn push(&mut self, bus: u8, address: u32, age: u16, dat: &[u8]) {
        if self.count >= MAX_FRAMES || dat.len() > 8 || !is_wanted(bus, address) {
            return;
        }
        let Ok(addr) = u16::try_from(address) else {
            return;
        };
        let Ok(len) = u8::try_from(dat.len()) else {
            return;
        };
        self.buf.push(bus);
        self.buf.extend_from_slice(&addr.to_le_bytes());
        self.buf.extend_from_slice(&age.to_le_bytes());
        self.buf.push(len);
        let mut padded = [0_u8; 8];
        padded[..dat.len()].copy_from_slice(dat);
        self.buf.extend_from_slice(&padded);
        self.count += 1;
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        if self.count == 0 {
            return None;
        }
        let count = u16::try_from(self.count).unwrap_or(u16::MAX);
        self.buf[3..5].copy_from_slice(&count.to_le_bytes());
        Some(self.buf)
    }
}

/// Pack structured `(logMonoTime_ns, frames)` batches into the v2 wire payload.
pub fn pack_records(batches: &[CanBatch], now_ns: u64) -> Option<Vec<u8>> {
    let mut builder = BatchBuilder::new();
    for batch in batches {
        let age = age_ms(now_ns, batch.log_mono_time);
        for frame in &batch.frames {
            builder.push(frame.src, frame.address, age, &frame.dat);
            if builder.is_full() {
                return builder.finish();
            }
        }
    }
    builder.finish()
}

/// Decode raw capnp `can` Event messages directly from flat slices and pack wanted GM frames.
pub fn pack_raw(raws: &[Vec<u8>], now_ns: u64) -> Option<Vec<u8>> {
    let mut builder = BatchBuilder::new();
    for raw in raws {
        let mut slice = raw.as_slice();
        let Ok(message) =
            capnp::serialize::read_message_from_flat_slice(&mut slice, ReaderOptions::new())
        else {
            continue;
        };
        let Ok(root) = message.get_root::<event::Reader<'_>>() else {
            continue;
        };
        let Ok(event::Which::Can(Ok(frames))) = root.which() else {
            continue;
        };
        let age = age_ms(now_ns, root.get_log_mono_time());
        for frame in frames.iter() {
            let bus = frame.get_src();
            let address = frame.get_address();
            if !is_wanted(bus, address) {
                continue;
            }
            let Ok(dat) = frame.get_dat() else {
                continue;
            };
            builder.push(bus, address, age, dat);
            if builder.is_full() {
                return builder.finish();
            }
        }
    }
    builder.finish()
}
