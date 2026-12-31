//! Compact binary wire codec, RLE compression, and MTU-safe datagram framing.

use bevy::math::Vec2;

/// 4-byte protocol magic (`PCN` + version 1).
pub const WIRE_MAGIC: [u8; 4] = [b'P', b'C', b'N', 1];
/// Maximum payload per single UDP datagram (stays safely below 1400-byte MTU).
pub const MAX_CHUNK_PAYLOAD: usize = 1150;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Unreliable = 0,
    Reliable = 1,
    Ack = 2,
    Ping = 3,
    Pong = 4,
    Hello = 5,
    Welcome = 6,
    Bye = 7,
    LanBeacon = 8,
    LanProbe = 9,
}

impl Channel {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Unreliable),
            1 => Some(Self::Reliable),
            2 => Some(Self::Ack),
            3 => Some(Self::Ping),
            4 => Some(Self::Pong),
            5 => Some(Self::Hello),
            6 => Some(Self::Welcome),
            7 => Some(Self::Bye),
            8 => Some(Self::LanBeacon),
            9 => Some(Self::LanProbe),
            _ => None,
        }
    }
}

/// Decoded UDP datagram header + slice payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketFrame {
    pub channel: Channel,
    pub session_id: u8,
    pub ignore_session: bool,
    pub seq: u32,
    pub chunk_idx: u16,
    pub chunk_total: u16,
    pub payload: Vec<u8>,
}

impl PacketFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = WireWriter::with_capacity(16 + self.payload.len());
        w.write_raw(&WIRE_MAGIC);
        w.write_u8(self.channel as u8);
        w.write_u8(self.session_id);
        w.write_u8(u8::from(self.ignore_session));
        w.write_u32(self.seq);
        w.write_u16(self.chunk_idx);
        w.write_u16(self.chunk_total);
        w.write_raw(&self.payload);
        w.into_bytes()
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 15 || bytes[0..4] != WIRE_MAGIC {
            return None;
        }
        let mut r = WireReader::new(&bytes[4..]);
        let channel = Channel::from_u8(r.read_u8()?)?;
        let session_id = r.read_u8()?;
        let ignore_session = r.read_u8()? != 0;
        let seq = r.read_u32()?;
        let chunk_idx = r.read_u16()?;
        let chunk_total = r.read_u16()?;
        let payload = r.read_rest().to_vec();
        Some(Self {
            channel,
            session_id,
            ignore_session,
            seq,
            chunk_idx,
            chunk_total,
            payload,
        })
    }
}

/// Little-endian binary writer with zero external dependencies.
#[derive(Debug, Default, Clone)]
pub struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn write_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }

    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_vec2(&mut self, v: Vec2) {
        self.write_f32(v.x);
        self.write_f32(v.y);
    }

    pub fn write_str(&mut self, s: &str) {
        let b = s.as_bytes();
        let len = b.len().min(u16::MAX as usize) as u16;
        self.write_u16(len);
        self.buf.extend_from_slice(&b[..len as usize]);
    }

    pub fn write_bytes(&mut self, b: &[u8]) {
        self.write_u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }
}

/// Little-endian binary reader.
#[derive(Debug, Clone)]
pub struct WireReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub fn read_rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.remaining() < n {
            return None;
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Some(s)
    }

    pub fn read_bool(&mut self) -> Option<bool> {
        Some(self.read_u8()? != 0)
    }

    pub fn read_u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub fn read_i8(&mut self) -> Option<i8> {
        Some(self.read_u8()? as i8)
    }

    pub fn read_u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    pub fn read_i16(&mut self) -> Option<i16> {
        Some(i16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    pub fn read_u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    pub fn read_i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    pub fn read_u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub fn read_f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    pub fn read_f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub fn read_vec2(&mut self) -> Option<Vec2> {
        Some(Vec2::new(self.read_f32()?, self.read_f32()?))
    }

    pub fn read_str(&mut self) -> Option<String> {
        let len = self.read_u16()? as usize;
        let bytes = self.take(len)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn read_bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.read_u32()? as usize;
        Some(self.take(len)?.to_vec())
    }
}

/// Simple run-length encoding for byte grids (destructible tilemaps, masks).
pub fn rle_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 2);
    let mut i = 0;
    while i < input.len() {
        let val = input[i];
        let mut run = 1u8;
        while i + (run as usize) < input.len() && input[i + (run as usize)] == val && run < 255 {
            run += 1;
        }
        out.push(run);
        out.push(val);
        i += run as usize;
    }
    out
}

/// Decodes a byte slice produced by [`rle_encode`].
pub fn rle_decode(encoded: &[u8], max_len: usize) -> Option<Vec<u8>> {
    if !encoded.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::new();
    let (pairs, _) = encoded.as_chunks::<2>();
    for &[count_u8, val] in pairs {
        let count = count_u8 as usize;
        if out.len().saturating_add(count) > max_len {
            return None;
        }
        out.resize(out.len() + count, val);
    }
    Some(out)
}
