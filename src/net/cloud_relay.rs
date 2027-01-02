//! Cloudflare Durable Object `wss://` Cloud Relay client/host transport with
//! 4-character room codes (`K7Q2`) and per-tick binary frame batching.
//!
//! Works identically on native desktop (`rustls` + background thread) and
//! `wasm32` browsers (`web_sys::WebSocket`, zero UDP sockets, zero `unsafe`).
//!
//! Binary WebSocket message layout (`RelayBatch`):
//! Repeated records `[peer_slot: u8][len_lo: u8][len_hi: u8][PacketFrame bytes...]`.
//! - Host -> Relay: `peer_slot` is target client slot (`1..=3`) or `0xFF` (broadcast).
//! - Relay -> Host: `peer_slot` is authenticated sender client slot (`1..=3`).
//! - Client <-> Relay: `peer_slot` is `0` (Host).

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;

use super::ws_bridge::parse_ws_url;

/// Unambiguous 32-char alphabet (`23456789ABCDEFGHJKLMNPQRSTUVWXYZ` — no `0/O/1/I`).
const CLOUD_CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

/// Length of a Cloudflare Cloud Room code (e.g. `K7Q2`).
pub const CLOUD_CODE_LEN: usize = 4;

/// Special `peer_slot` tag requesting the relay to broadcast a Host record to
/// every currently connected client slot (`1..=3`).
pub const RELAY_BROADCAST_SLOT: u8 = 0xFF;

/// Synthetic localhost port base representing relay peer slots (`10000 + slot`).
pub(crate) const RELAY_ADDR_BASE_PORT: u16 = 10_000;

/// Soft outbound batch ceiling before flushing immediately (stays safely under
/// the Worker's `32_768`-byte per-message cap).
const MAX_OUTBOUND_BATCH_BYTES: usize = 24_576;
const MAX_FRAME_BYTES: usize = 2048;

/// Returns `true` if `input` is a valid 4-character Cloud Room code (`K7Q2`).
pub fn is_cloud_room_code(input: &str) -> bool {
    normalize_cloud_room_code(input).is_some()
}

/// Normalizes a 4-character Cloud Room code to uppercase, or returns `None` if invalid.
pub fn normalize_cloud_room_code(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.len() != CLOUD_CODE_LEN {
        return None;
    }
    let mut out = String::with_capacity(CLOUD_CODE_LEN);
    for b in trimmed.bytes() {
        let up = b.to_ascii_uppercase();
        if !CLOUD_CODE_ALPHABET.contains(&up) {
            return None;
        }
        out.push(up as char);
    }
    Some(out)
}

/// Generates a 4-character Cloud Room code from a caller-supplied entropy `seed`.
pub fn generate_cloud_room_code(seed: u64) -> String {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut out = String::with_capacity(CLOUD_CODE_LEN);
    for _ in 0..CLOUD_CODE_LEN {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let idx = ((state >> 59) as usize) & 31;
        out.push(CLOUD_CODE_ALPHABET[idx] as char);
    }
    out
}

/// Builds the full WebSocket relay endpoint URL for `code` and role (`host` / `client`),
/// normalizing `https://` -> `wss://` and `http://` -> `ws://`.
pub fn build_cloud_relay_url(
    relay_base: &str,
    code: &str,
    is_host: bool,
) -> Result<String, String> {
    let clean_code = normalize_cloud_room_code(code)
        .ok_or_else(|| format!("INVALID CLOUD ROOM CODE: {}", code.trim()))?;
    let parsed = parse_ws_url(relay_base)?;
    let mut base = parsed.to_ws_url();
    while base.ends_with('/') {
        base.pop();
    }
    let role = if is_host { "host" } else { "client" };
    Ok(format!("{base}/{clean_code}?role={role}"))
}

/// Maps a relay peer slot (`0` = Host, `1..=3` = Client, `0xFF` = Broadcast) to
/// a deterministic synthetic `SocketAddr` so [`super::UdpNetPeer`] tracks peers identically.
pub(crate) fn relay_slot_to_addr(slot: u8) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        RELAY_ADDR_BASE_PORT + slot as u16,
    )
}

/// Extracts the relay peer slot (`0..=3` or `0xFF`) from a synthetic relay `SocketAddr`.
pub(crate) fn addr_to_relay_slot(addr: SocketAddr) -> Option<u8> {
    let port = addr.port().checked_sub(RELAY_ADDR_BASE_PORT)?;
    u8::try_from(port).ok()
}

/// Encodes one or more `(peer_slot, frame_bytes)` records into a single `RelayBatch` message.
pub fn encode_relay_batch(records: &[(u8, &[u8])]) -> Vec<u8> {
    let total: usize = records.iter().map(|(_, f)| 3 + f.len()).sum();
    let mut out = Vec::with_capacity(total);
    for &(slot, frame) in records {
        if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
            continue;
        }
        out.push(slot);
        out.extend_from_slice(&(frame.len() as u16).to_le_bytes());
        out.extend_from_slice(frame);
    }
    out
}

/// Decodes a `RelayBatch` binary message into `(peer_slot, frame_bytes)` records.
pub fn decode_relay_batch(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 3 <= bytes.len() {
        let slot = bytes[offset];
        let len = u16::from_le_bytes([bytes[offset + 1], bytes[offset + 2]]) as usize;
        if len == 0 || len > MAX_FRAME_BYTES || offset + 3 + len > bytes.len() {
            break;
        }
        out.push((slot, bytes[offset + 3..offset + 3 + len].to_vec()));
        offset += 3 + len;
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use super::super::ws_bridge::{
        OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, WsFragState, open_ws_client_transport, parse_ws_url,
        read_ws_frame, write_ws_frame,
    };

    const MAX_QUEUE: usize = 2048;

    pub(super) struct NativeRelayWs {
        connected: Arc<AtomicBool>,
        closed: Arc<AtomicBool>,
        disconnect_reported: AtomicBool,
        last_error: Arc<Mutex<Option<String>>>,
        rx_queue: Arc<Mutex<VecDeque<Vec<u8>>>>,
        tx_queue: Arc<Mutex<VecDeque<Vec<u8>>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl NativeRelayWs {
        pub(super) fn connect(url: &str, bearer_token: Option<&str>) -> Result<Self, String> {
            let parsed = parse_ws_url(url)?;
            if parsed.tls && !cfg!(feature = "net_tls") {
                return Err("WSS TLS SUPPORT NOT COMPILED (ENABLE net_tls)".to_string());
            }
            let connected = Arc::new(AtomicBool::new(false));
            let closed = Arc::new(AtomicBool::new(false));
            let last_error = Arc::new(Mutex::new(None));
            let rx_queue: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::new(Mutex::new(VecDeque::new()));
            let tx_queue: Arc<Mutex<VecDeque<Vec<u8>>>> = Arc::new(Mutex::new(VecDeque::new()));
            let stop = Arc::new(AtomicBool::new(false));

            let token_owned = bearer_token.map(ToOwned::to_owned);
            let conn_flag = Arc::clone(&connected);
            let closed_flag = Arc::clone(&closed);
            let err_slot = Arc::clone(&last_error);
            let rx_bg = Arc::clone(&rx_queue);
            let tx_bg = Arc::clone(&tx_queue);
            let stop_flag = Arc::clone(&stop);

            let handle = thread::spawn(move || {
                let mut transport =
                    match open_ws_client_transport(&parsed, token_owned.as_deref(), &stop_flag) {
                        Ok(t) => t,
                        Err(err) => {
                            if let Ok(mut g) = err_slot.lock() {
                                *g = Some(err);
                            }
                            closed_flag.store(true, Ordering::Relaxed);
                            return;
                        }
                    };
                conn_flag.store(true, Ordering::Relaxed);
                transport.set_read_timeout(Some(Duration::from_millis(2)));

                let mut frag = WsFragState::default();
                while !stop_flag.load(Ordering::Relaxed) {
                    // 1. Flush queued outbound batches.
                    let mut outbound = Vec::new();
                    if let Ok(mut q) = tx_bg.lock() {
                        while let Some(pkt) = q.pop_front() {
                            outbound.push(pkt);
                        }
                    }
                    let mut write_failed = false;
                    for pkt in outbound {
                        if write_ws_frame(&mut transport, OP_BINARY, &pkt, true).is_err() {
                            write_failed = true;
                            break;
                        }
                    }
                    if write_failed {
                        if let Ok(mut g) = err_slot.lock() {
                            *g = Some("RELAY CONNECTION CLOSED".to_string());
                        }
                        break;
                    }

                    // 2. Poll inbound WS frame (2 ms read timeout).
                    match read_ws_frame(&mut transport, &mut frag) {
                        Ok(Some(frame)) => match frame.opcode {
                            OP_BINARY => {
                                if !frame.payload.is_empty()
                                    && let Ok(mut q) = rx_bg.lock()
                                {
                                    if q.len() >= MAX_QUEUE {
                                        q.pop_front();
                                    }
                                    q.push_back(frame.payload);
                                }
                            }
                            OP_PING => {
                                let _ =
                                    write_ws_frame(&mut transport, OP_PONG, &frame.payload, true);
                            }
                            OP_CLOSE => {
                                let reason = if frame.payload.len() >= 2 {
                                    let code =
                                        u16::from_be_bytes([frame.payload[0], frame.payload[1]]);
                                    let text = String::from_utf8_lossy(&frame.payload[2..])
                                        .trim()
                                        .to_string();
                                    if !text.is_empty() {
                                        text
                                    } else if code == 4001 {
                                        "HOST CLOSED ROOM".to_string()
                                    } else if code == 4004 {
                                        "ROOM NOT FOUND".to_string()
                                    } else {
                                        "DISCONNECTED".to_string()
                                    }
                                } else {
                                    "DISCONNECTED".to_string()
                                };
                                let _ = write_ws_frame(&mut transport, OP_CLOSE, &[], true);
                                if let Ok(mut g) = err_slot.lock()
                                    && g.is_none()
                                {
                                    *g = Some(reason);
                                }
                                break;
                            }
                            _ => {}
                        },
                        Ok(None) => {}
                        Err(_) => {
                            if let Ok(mut g) = err_slot.lock()
                                && g.is_none()
                            {
                                *g = Some("RELAY STREAM DISCONNECTED".to_string());
                            }
                            break;
                        }
                    }
                }
                let _ = write_ws_frame(&mut transport, OP_CLOSE, &[], true);
                conn_flag.store(false, Ordering::Relaxed);
                closed_flag.store(true, Ordering::Relaxed);
            });

            Ok(Self {
                connected,
                closed,
                disconnect_reported: AtomicBool::new(false),
                last_error,
                rx_queue,
                tx_queue,
                stop,
                handle: Some(handle),
            })
        }

        pub(super) fn is_open(&self) -> bool {
            self.connected.load(Ordering::Relaxed)
        }

        pub(super) fn send(&self, data: &[u8]) {
            if self.closed.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(mut q) = self.tx_queue.lock() {
                if q.len() >= 128 {
                    q.pop_front();
                }
                q.push_back(data.to_vec());
            }
        }

        pub(super) fn try_recv(&self) -> Option<Vec<u8>> {
            self.rx_queue.lock().ok().and_then(|mut q| q.pop_front())
        }

        pub(super) fn take_closed_reason(&self) -> Option<String> {
            if self.closed.load(Ordering::Relaxed)
                && !self.disconnect_reported.swap(true, Ordering::Relaxed)
            {
                let reason = self
                    .last_error
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| "disconnected".to_string());
                Some(reason)
            } else {
                None
            }
        }
    }

    impl Drop for NativeRelayWs {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            // Detach to avoid stalling the UI thread on slow remote TCP timeouts.
            let _ = self.handle.take();
        }
    }
}

/// Cross-platform batched WebSocket relay transport for [`super::UdpNetPeer`].
pub(crate) struct RelaySocket {
    #[cfg(not(target_arch = "wasm32"))]
    inner: native::NativeRelayWs,
    #[cfg(target_arch = "wasm32")]
    inner: super::wasm_ws::WasmWsClient,
    tx_batch: Mutex<Vec<u8>>,
    rx_records: Mutex<VecDeque<(u8, Vec<u8>)>>,
}

impl RelaySocket {
    pub(crate) fn connect(url: &str, bearer_token: Option<&str>) -> Result<Self, String> {
        #[cfg(not(target_arch = "wasm32"))]
        let inner = native::NativeRelayWs::connect(url, bearer_token)?;
        #[cfg(target_arch = "wasm32")]
        let inner = {
            let _ = bearer_token;
            super::wasm_ws::WasmWsClient::connect(url)?
        };
        Ok(Self {
            inner,
            tx_batch: Mutex::new(Vec::with_capacity(2048)),
            rx_records: Mutex::new(VecDeque::new()),
        })
    }

    pub(crate) fn is_open(&self) -> bool {
        self.inner.is_open()
    }

    /// Appends one `PacketFrame` destined for `target_slot` (`0` = Host, `1..=3` = Client,
    /// `0xFF` = Broadcast) to the current tick's batch, auto-flushing if the batch grows large.
    pub(crate) fn queue_frame(&self, target_slot: u8, frame: &[u8]) {
        if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
            return;
        }
        let flush_now = {
            let Ok(mut buf) = self.tx_batch.lock() else {
                return;
            };
            buf.push(target_slot);
            buf.extend_from_slice(&(frame.len() as u16).to_le_bytes());
            buf.extend_from_slice(frame);
            buf.len() >= MAX_OUTBOUND_BATCH_BYTES
        };
        if flush_now {
            self.flush();
        }
    }

    /// Flushes all frames queued during the current tick as 1 binary WebSocket message.
    pub(crate) fn flush(&self) {
        let payload = {
            let Ok(mut buf) = self.tx_batch.lock() else {
                return;
            };
            if buf.is_empty() {
                return;
            }
            std::mem::take(&mut *buf)
        };
        self.inner.send(&payload);
    }

    /// Pops the next decoded `(peer_slot, frame_bytes)` record received from the relay.
    pub(crate) fn recv_frame(&self, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
        let mut rx = self.rx_records.lock().ok()?;
        while rx.is_empty() {
            let raw = self.inner.try_recv()?;
            for rec in decode_relay_batch(&raw) {
                rx.push_back(rec);
            }
        }
        let (slot, frame) = rx.pop_front()?;
        let n = frame.len().min(buf.len());
        buf[..n].copy_from_slice(&frame[..n]);
        Some((n, relay_slot_to_addr(slot)))
    }

    pub(crate) fn take_closed_reason(&self) -> Option<String> {
        self.inner.take_closed_reason()
    }
}
