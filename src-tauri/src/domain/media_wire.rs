use bytes::{BufMut, Bytes, BytesMut};
use serde::Deserialize;

// Canonical wire constants. The viewer imports a checked snapshot of these values.
pub(super) const CHANNEL: &str = "slisic.media.v3";
pub(super) const MAGIC: u32 = 0x534c4832;
pub(super) const PROBE_MAGIC: u32 = 0x534c5031;
pub(super) const PROBE_SDP: &str = "a=x-slisic-probe:1";
pub(super) const HEADER: usize = 20;
pub(super) const PAYLOAD: usize = 1080;
pub(super) const EOF: u8 = 1;
pub(super) const PARITY: u8 = 2;
pub(super) const SEGMENT_MS: u32 = 2048;
pub(super) const RATES: [u32; 4] = [64, 96, 128, 192];
pub(super) const FRAGMENT_ERROR: &str = "fragment_error";
pub(super) const FRAGMENT_ERRORS: [&str; 4] = ["stale", "busy", "encode_error", "invalid_segment"];
pub(super) const FIELD: u16 = 0x11d;
pub(super) const MAX_DATA: usize = 199; // 199 + ceil(199 * 0.28) = 255.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentError {
    Stale,
    Busy,
    EncodeError,
    InvalidSegment,
}

impl FragmentError {
    pub fn code(self) -> &'static str {
        FRAGMENT_ERRORS[self as usize]
    }

    pub fn response(self, id: u32) -> String {
        serde_json::json!({ "type": FRAGMENT_ERROR, "id": id, "code": self.code() }).to_string()
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub(super) struct Segment {
    pub epoch: u64,
    pub track: u32,
    pub seg: u32,
    pub rate: u32,
    pub init: bool,
}

#[derive(Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Request {
    Get {
        id: u32,
        #[serde(flatten)]
        segment: Segment,
        loss: f32,
    },
    Nack {
        id: u32,
        missing: Vec<u16>,
    },
    Cancel {
        id: u32,
    },
}

pub(super) fn redundancy(count: usize, loss: f32) -> usize {
    if loss <= 0.002 {
        0
    } else {
        let ppm = ((3.2 * loss).clamp(0.12, 0.28) * 1_000_000.).round() as usize;
        (count * ppm).div_ceil(1_000_000)
    }
}

const fn field_tables() -> ([u8; 510], [usize; 256]) {
    let mut exp = [0; 510];
    let mut log = [0; 256];
    let mut v = 1u16;
    let mut i = 0;
    while i < 255 {
        exp[i] = v as u8;
        exp[i + 255] = v as u8;
        log[v as usize] = i;
        v <<= 1;
        if v >= 256 {
            v ^= FIELD
        }
        i += 1;
    }
    (exp, log)
}
static TABLES: ([u8; 510], [usize; 256]) = field_tables();

// Systematic Cauchy generator [I; 1/(row XOR column)]. Distinct indices
// make every square minor nonsingular. The final short shard is zero padded.
fn parity(body: &[u8], row: usize, out: &mut [u8]) {
    let (exp, log) = &TABLES;
    for (column, chunk) in body.chunks(PAYLOAD).enumerate() {
        let factor = 255 - log[row ^ column];
        for (to, &from) in out.iter_mut().zip(chunk) {
            if from != 0 {
                *to ^= exp[log[from as usize] + factor];
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Asset {
    pub body: Bytes,
    pub data: usize,
    pub parity: usize,
}

impl Asset {
    pub fn new(body: Bytes, loss: f32) -> Self {
        let data = body.len().div_ceil(PAYLOAD).max(1);
        assert!(data <= MAX_DATA);
        Self {
            body,
            data,
            parity: redundancy(data, loss),
        }
    }
    pub fn frame(&self, id: u32, seq: usize, repair: bool, last: bool) -> Bytes {
        let check = seq >= self.data;
        let mut packet = BytesMut::with_capacity(HEADER + PAYLOAD);
        packet.put_u32(MAGIC);
        packet.put_u32(id);
        packet.put_u16(seq as u16);
        packet.put_u16(self.data as u16);
        packet.put_u16(self.parity as u16);
        packet.put_u8(repair as u8);
        packet.put_u8(if last { EOF } else { 0 } | if check { PARITY } else { 0 });
        packet.put_u32(self.body.len() as u32);
        if check {
            packet.resize(HEADER + PAYLOAD, 0);
            parity(&self.body, seq, &mut packet[HEADER..]);
        } else {
            let start = seq * PAYLOAD;
            packet.extend_from_slice(&self.body[start..self.body.len().min(start + PAYLOAD)]);
        }
        packet.freeze()
    }
}

#[cfg(test)]
#[path = "media_wire.test.rs"]
mod tests;
