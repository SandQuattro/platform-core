//! Transparent RFC 6455 WebSocket (`ws://` / `wss://`) <-> UDP bridge and
//! Tailscale Funnel lifecycle helpers for inviting friends without Tailscale.
//!
//! Architecture:
//! - **Host** starts [`WsHostBridge`] on `127.0.0.1:<ws_port>` (default `7778`)
//!   and optionally publishes it on the public internet via
//!   `tailscale funnel --yes --bg --https=443 --set-path=/<path> http://127.0.0.1:<ws_port>`.
//!   Each incoming WebSocket client gets its own ephemeral local `UdpSocket`
//!   forwarding binary frames 1-to-1 into the Host's [`super::UdpNetPeer`], so
//!   all game protocol, reliable chunking, ping, interpolation, and prediction
//!   work identically without changes.
//! - **Client (no Tailscale needed)** passes `wss://<host>.ts.net/<path>` (or
//!   `ws://...`) to [`WsClientBridge::connect`], which opens a local UDP socket
//!   for `UdpNetPeer::connect(bridge.local_addr(), ...)` and pumps UDP datagrams
//!   over a `TCP_NODELAY` TLS WebSocket stream in a background thread.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default local TCP port for the WebSocket <-> UDP bridge behind Tailscale Funnel.
pub const DEFAULT_WS_BRIDGE_PORT: u16 = 7778;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const OP_CONTINUATION: u8 = 0x0;
pub(crate) const OP_BINARY: u8 = 0x2;
pub(crate) const OP_CLOSE: u8 = 0x8;
pub(crate) const OP_PING: u8 = 0x9;
pub(crate) const OP_PONG: u8 = 0xA;
const MAX_WS_PAYLOAD: usize = 65_536;

/// Parsed WebSocket endpoint URL (`ws://`, `wss://`, `http://`, or `https://`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWsUrl {
    pub tls: bool,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl ParsedWsUrl {
    /// Formats as a canonical `ws://` or `wss://` URL (normalizing `http://` and
    /// `https://`, lowercasing the host, and preserving the case-sensitive path).
    pub fn to_ws_url(&self) -> String {
        let scheme = if self.tls { "wss" } else { "ws" };
        let default_port = if self.tls { 443 } else { 80 };
        let host = self.host.to_ascii_lowercase();
        if self.port == default_port {
            format!("{scheme}://{host}{}", self.path)
        } else {
            format!("{scheme}://{host}:{}{}", self.port, self.path)
        }
    }
}

/// Returns `true` if `input` starts with a WebSocket or HTTP(S) URL scheme.
pub fn is_ws_url(input: &str) -> bool {
    let lower = input.trim().to_ascii_lowercase();
    lower.starts_with("wss://")
        || lower.starts_with("ws://")
        || lower.starts_with("https://")
        || lower.starts_with("http://")
}

/// Parses `wss://host[:port][/path]` or `ws://host[:port][/path]` (also
/// accepts `https://` as `wss://` and `http://` as `ws://`).
pub fn parse_ws_url(input: &str) -> Result<ParsedWsUrl, String> {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (tls, rest) = if lower.starts_with("wss://") {
        (true, &trimmed[6..])
    } else if lower.starts_with("https://") {
        (true, &trimmed[8..])
    } else if lower.starts_with("ws://") {
        (false, &trimmed[5..])
    } else if lower.starts_with("http://") {
        (false, &trimmed[7..])
    } else {
        return Err(format!("NOT A WS/WSS URL: {trimmed}"));
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(format!("MISSING HOST IN URL: {trimmed}"));
    }

    let default_port = if tls { 443 } else { 80 };
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| format!("INVALID PORT IN URL: {trimmed}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err(format!("MISSING HOST IN URL: {trimmed}"));
    }

    Ok(ParsedWsUrl {
        tls,
        host,
        port,
        path,
    })
}

/// Minimal RFC 3174 SHA-1 implementation solely for RFC 6455 `Sec-WebSocket-Accept`.
pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Computes the RFC 6455 `Sec-WebSocket-Accept` header value for `client_key`.
pub(crate) fn compute_ws_accept(client_key: &str) -> String {
    let combined = format!("{}{WS_GUID}", client_key.trim());
    base64_encode(&sha1(combined.as_bytes()))
}

fn pseudo_random_bytes<const N: usize>() -> [u8; N] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0x1234_5678_9ABC_DEF0u128, |d| d.as_nanos());
    let mut state = (nanos as u64) ^ ((nanos >> 64) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut out = [0u8; N];
    for b in &mut out {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *b = (state >> 56) as u8;
    }
    out
}

pub(crate) struct WsFrame {
    pub(crate) opcode: u8,
    pub(crate) payload: Vec<u8>,
}

pub(crate) fn write_ws_frame<W: Write>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
    masked: bool,
) -> io::Result<()> {
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0F));
    let mask_bit = if masked { 0x80 } else { 0x00 };
    let len = payload.len();
    if len <= 125 {
        header.push(mask_bit | len as u8);
    } else if len <= u16::MAX as usize {
        header.push(mask_bit | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    if masked {
        let mask = pseudo_random_bytes::<4>();
        header.extend_from_slice(&mask);
        writer.write_all(&header)?;
        let mut masked_payload = payload.to_vec();
        for (i, b) in masked_payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        writer.write_all(&masked_payload)?;
    } else {
        writer.write_all(&header)?;
        writer.write_all(payload)?;
    }
    writer.flush()
}

fn read_exact_or_timeout<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    let mut spins = 0u32;
    while read < buf.len() {
        match reader.read(&mut buf[read..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof")),
            Ok(n) => {
                read += n;
                spins = 0;
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                if read == 0 {
                    return Ok(false);
                }
                spins += 1;
                if spins > 2500 {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "ws header timeout"));
                }
                // Finish reading the rest of an already-started frame.
                thread::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn read_exact_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<()> {
    let mut read = 0;
    let mut spins = 0u32;
    while read < buf.len() {
        match reader.read(&mut buf[read..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof")),
            Ok(n) => {
                read += n;
                spins = 0;
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                spins += 1;
                if spins > 2500 {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "ws frame timeout"));
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Persistent reassembly state across calls to [`read_ws_frame`] so RFC 6455
/// control frames (`PING`/`PONG`/`CLOSE`) interleaved between fragmented data
/// frames (`FIN=0` -> `PING` -> `CONTINUATION`) never corrupt the in-flight message.
#[derive(Default)]
pub(crate) struct WsFragState {
    opcode: Option<u8>,
    buf: Vec<u8>,
}

pub(crate) fn read_ws_frame<R: Read>(
    reader: &mut R,
    frag: &mut WsFragState,
) -> io::Result<Option<WsFrame>> {
    loop {
        let mut head = [0u8; 2];
        if !read_exact_or_timeout(reader, &mut head)? {
            return Ok(None);
        }
        let fin = (head[0] & 0x80) != 0;
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        let mut len = (head[1] & 0x7F) as usize;
        if len == 126 {
            let mut ext = [0u8; 2];
            read_exact_full(reader, &mut ext)?;
            len = u16::from_be_bytes(ext) as usize;
        } else if len == 127 {
            let mut ext = [0u8; 8];
            read_exact_full(reader, &mut ext)?;
            len = u64::from_be_bytes(ext) as usize;
        }
        if len > MAX_WS_PAYLOAD || frag.buf.len().saturating_add(len) > MAX_WS_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ws frame too large",
            ));
        }
        let mask = if masked {
            let mut m = [0u8; 4];
            read_exact_full(reader, &mut m)?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        if len > 0 {
            read_exact_full(reader, &mut payload)?;
        }
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        // Control frames (PING/PONG/CLOSE, opcode >= 0x8) may interleave inside a
        // fragmented data message without disturbing `frag`.
        if opcode >= 0x8 {
            return Ok(Some(WsFrame { opcode, payload }));
        }
        if frag.opcode.is_none() {
            if opcode == OP_CONTINUATION {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected ws continuation frame",
                ));
            }
            if fin {
                return Ok(Some(WsFrame { opcode, payload }));
            }
            frag.opcode = Some(opcode);
            frag.buf = payload;
        } else {
            if opcode != OP_CONTINUATION {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected ws continuation frame",
                ));
            }
            frag.buf.extend_from_slice(&payload);
            if fin {
                let op = frag.opcode.take().unwrap_or(OP_BINARY);
                let out = std::mem::take(&mut frag.buf);
                return Ok(Some(WsFrame {
                    opcode: op,
                    payload: out,
                }));
            }
        }
    }
}

fn read_http_headers<R: Read>(reader: &mut R) -> io::Result<String> {
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while buf.len() < 8192 {
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    return Ok(String::from_utf8_lossy(&buf).into_owned());
                }
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "incomplete http headers",
    ))
}

fn find_header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    for line in headers.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().to_ascii_lowercase() == lower
        {
            return Some(v.trim());
        }
    }
    None
}

/// Host-side WebSocket -> local UDP bridge.
///
/// Accepts `ws://` connections (directly or via `tailscale funnel` TLS proxy)
/// and spawns one dedicated local UDP socket per client pointing at `target_udp`.
pub struct WsHostBridge {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WsHostBridge {
    /// Starts listening on `127.0.0.1:<ws_port>` (pass `0` for an ephemeral port)
    /// and forwards each WebSocket client to `target_udp`.
    pub fn start(ws_port: u16, target_udp: SocketAddr) -> io::Result<Self> {
        let listener =
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), ws_port))?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let client_stop = Arc::clone(&stop_flag);
                        thread::spawn(move || {
                            let _ = handle_host_ws_client(stream, target_udp, client_stop);
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            local_addr,
            stop,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for WsHostBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_host_ws_client(
    mut stream: TcpStream,
    target_udp: SocketAddr,
    stop: Arc<AtomicBool>,
) -> io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let req = read_http_headers(&mut stream)?;
    let Some(key) = find_header(&req, "Sec-WebSocket-Key") else {
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nBroforce WebSocket Bridge Ready\n",
        );
        return Ok(());
    };
    let accept = compute_ws_accept(key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()?;

    // Dedicated UDP socket so `UdpNetPeer` identifies each WS client by unique SocketAddr!
    let udp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))?;
    udp.connect(target_udp)?;
    udp.set_nonblocking(true)?;

    let _ = stream.set_read_timeout(Some(Duration::from_millis(5)));
    let writer_stream = Arc::new(Mutex::new(stream.try_clone()?));
    let writer_stream_tx = Arc::clone(&writer_stream);
    let udp_recv = udp.try_clone()?;
    let done = Arc::new(AtomicBool::new(false));
    let done_tx = Arc::clone(&done);
    let stop_tx = Arc::clone(&stop);

    // Pump UDP (Host UdpNetPeer) -> WebSocket client (serialized under `writer_stream` mutex).
    let writer_handle = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !stop_tx.load(Ordering::Relaxed) && !done_tx.load(Ordering::Relaxed) {
            match udp_recv.recv(&mut buf) {
                Ok(n) if n > 0 => {
                    let ok = writer_stream_tx.lock().ok().is_some_and(|mut w| {
                        write_ws_frame(&mut *w, OP_BINARY, &buf[..n], false).is_ok()
                    });
                    if !ok {
                        break;
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
        done_tx.store(true, Ordering::Relaxed);
    });

    // Pump WebSocket client -> UDP (Host UdpNetPeer).
    let mut frag = WsFragState::default();
    while !stop.load(Ordering::Relaxed) && !done.load(Ordering::Relaxed) {
        match read_ws_frame(&mut stream, &mut frag) {
            Ok(Some(frame)) => match frame.opcode {
                OP_BINARY => {
                    let _ = udp.send(&frame.payload);
                }
                OP_PING => {
                    let ok = writer_stream.lock().ok().is_some_and(|mut w| {
                        write_ws_frame(&mut *w, OP_PONG, &frame.payload, false).is_ok()
                    });
                    if !ok {
                        break;
                    }
                }
                OP_CLOSE => {
                    if let Ok(mut w) = writer_stream.lock() {
                        let _ = write_ws_frame(&mut *w, OP_CLOSE, &[], false);
                    }
                    break;
                }
                _ => {}
            },
            Ok(None) => {}
            Err(_) => break,
        }
    }

    done.store(true, Ordering::Relaxed);
    let _ = writer_handle.join();
    Ok(())
}

/// Client-side local UDP <-> remote `ws://` / `wss://` bridge.
///
/// Opens a local UDP socket at [`Self::local_addr`] so [`super::UdpNetPeer::connect`]
/// can talk to a remote Tailscale Funnel (`wss://...`) host transparently without
/// requiring Tailscale on the client machine.
pub struct WsClientBridge {
    local_udp_addr: SocketAddr,
    connected: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WsClientBridge {
    /// Starts the client WebSocket bridge in a background thread.
    pub fn connect(url: &str) -> Result<Self, String> {
        let parsed = parse_ws_url(url)?;
        if parsed.tls && !cfg!(all(feature = "net_tls", not(target_arch = "wasm32"))) {
            return Err("WSS TLS SUPPORT NOT COMPILED (ENABLE net_tls)".to_string());
        }
        let udp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .map_err(|e| format!("WS BRIDGE UDP BIND FAILED: {e}"))?;
        udp.set_nonblocking(true)
            .map_err(|e| format!("WS BRIDGE UDP SETUP FAILED: {e}"))?;
        let local_udp_addr = udp
            .local_addr()
            .map_err(|e| format!("WS BRIDGE ADDR FAILED: {e}"))?;

        let connected = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));

        let conn_flag = Arc::clone(&connected);
        let err_slot = Arc::clone(&last_error);
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            if let Err(err) = run_client_bridge(parsed, udp, conn_flag, stop_flag)
                && let Ok(mut guard) = err_slot.lock()
            {
                *guard = Some(err);
            }
        });

        Ok(Self {
            local_udp_addr,
            connected,
            last_error,
            stop,
            handle: Some(handle),
        })
    }

    /// Local UDP endpoint that `UdpNetPeer::connect` should target.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_udp_addr
    }

    /// Returns `true` once the TCP + TLS + WebSocket handshake has succeeded.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Returns the background connection error if the WS tunnel failed.
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for WsClientBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Detach instead of blocking the Bevy UI thread while a slow DNS/TCP connect times out.
        let _ = self.handle.take();
    }
}

pub(crate) enum ClientTransport {
    Plain(TcpStream),
    #[cfg(all(feature = "net_tls", not(target_arch = "wasm32")))]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for ClientTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            #[cfg(all(feature = "net_tls", not(target_arch = "wasm32")))]
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for ClientTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            #[cfg(all(feature = "net_tls", not(target_arch = "wasm32")))]
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            #[cfg(all(feature = "net_tls", not(target_arch = "wasm32")))]
            Self::Tls(s) => s.flush(),
        }
    }
}

impl ClientTransport {
    pub(crate) fn set_read_timeout(&mut self, dur: Option<Duration>) {
        match self {
            Self::Plain(s) => {
                let _ = s.set_read_timeout(dur);
            }
            #[cfg(all(feature = "net_tls", not(target_arch = "wasm32")))]
            Self::Tls(s) => {
                let _ = s.sock.set_read_timeout(dur);
            }
        }
    }
}

/// Opens a TCP (+ optional `rustls` TLS) RFC 6455 client WebSocket connection,
/// sending an optional `Authorization: Bearer <token>` header during the upgrade.
pub(crate) fn open_ws_client_transport(
    url: &ParsedWsUrl,
    bearer_token: Option<&str>,
    stop: &AtomicBool,
) -> Result<ClientTransport, String> {
    let addrs: Vec<SocketAddr> = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| format!("WS DNS FAILED ({}:{}): {e}", url.host, url.port))?
        .collect();
    let mut tcp_opt = None;
    let mut last_err = None;
    for addr in addrs {
        if stop.load(Ordering::Relaxed) {
            return Err("CANCELLED".to_string());
        }
        match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
            Ok(s) => {
                tcp_opt = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let tcp = tcp_opt.ok_or_else(|| {
        format!(
            "WS CONNECT FAILED ({}:{}): {}",
            url.host,
            url.port,
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no addresses".to_string())
        )
    })?;
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(8)));

    let mut transport = if url.tls {
        #[cfg(all(feature = "net_tls", not(target_arch = "wasm32")))]
        {
            let roots =
                rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| format!("TLS PROTOCOL CONFIG FAILED: {e}"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
            let server_name = rustls_pki_types::ServerName::try_from(url.host.clone())
                .map_err(|_| format!("INVALID TLS HOST: {}", url.host))?;
            let conn = rustls::ClientConnection::new(Arc::new(cfg), server_name)
                .map_err(|e| format!("TLS HANDSHAKE INIT FAILED: {e}"))?;
            ClientTransport::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
        }
        #[cfg(not(all(feature = "net_tls", not(target_arch = "wasm32"))))]
        {
            return Err("WSS TLS SUPPORT NOT COMPILED".to_string());
        }
    } else {
        ClientTransport::Plain(tcp)
    };

    let key = base64_encode(&pseudo_random_bytes::<16>());
    let expected_accept = compute_ws_accept(&key);
    let host_header = if (url.tls && url.port == 443) || (!url.tls && url.port == 80) {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let auth_line = match bearer_token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(tok) => format!("Authorization: Bearer {tok}\r\n"),
        None => String::new(),
    };
    let req = format!(
        "GET {} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         {auth_line}\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n",
        url.path
    );
    transport
        .write_all(req.as_bytes())
        .and_then(|_| transport.flush())
        .map_err(|e| format!("WS HANDSHAKE WRITE FAILED: {e}"))?;

    let resp =
        read_http_headers(&mut transport).map_err(|e| format!("WS HANDSHAKE READ FAILED: {e}"))?;
    let first_line = resp.lines().next().unwrap_or("");
    if !first_line.contains(" 101 ") {
        if first_line.contains(" 401 ") {
            return Err("RELAY UNAUTHORIZED (CHECK BROFORCE_ASSETS_TOKEN)".to_string());
        }
        if first_line.contains(" 404 ") {
            return Err("ROOM NOT FOUND".to_string());
        }
        if first_line.contains(" 409 ") {
            return Err("ROOM FULL OR CODE IN USE".to_string());
        }
        return Err(format!("WS UPGRADE REJECTED: {first_line}"));
    }
    let Some(accept) = find_header(&resp, "Sec-WebSocket-Accept") else {
        return Err("WS MISSING ACCEPT HEADER".to_string());
    };
    if accept != expected_accept {
        return Err("WS ACCEPT MISMATCH".to_string());
    }

    Ok(transport)
}

fn run_client_bridge(
    url: ParsedWsUrl,
    udp: UdpSocket,
    connected: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let mut transport = open_ws_client_transport(&url, None, &stop)?;

    connected.store(true, Ordering::Relaxed);
    transport.set_read_timeout(Some(Duration::from_millis(2)));

    let mut peer_udp_addr: Option<SocketAddr> = None;
    let mut udp_buf = [0u8; 2048];
    let mut frag = WsFragState::default();
    while !stop.load(Ordering::Relaxed) {
        // 1. Drain outbound UDP datagrams from local UdpNetPeer -> WS server.
        loop {
            match udp.recv_from(&mut udp_buf) {
                Ok((n, from)) if n > 0 => {
                    peer_udp_addr = Some(from);
                    if write_ws_frame(&mut transport, OP_BINARY, &udp_buf[..n], true).is_err() {
                        connected.store(false, Ordering::Relaxed);
                        return Err("WS CONNECTION CLOSED".to_string());
                    }
                }
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. Poll one inbound WS frame (2 ms read timeout keeps CPU low and latency crisp).
        match read_ws_frame(&mut transport, &mut frag) {
            Ok(Some(frame)) => match frame.opcode {
                OP_BINARY => {
                    if let Some(addr) = peer_udp_addr {
                        let _ = udp.send_to(&frame.payload, addr);
                    }
                }
                OP_PING => {
                    let _ = write_ws_frame(&mut transport, OP_PONG, &frame.payload, true);
                }
                OP_CLOSE => {
                    let _ = write_ws_frame(&mut transport, OP_CLOSE, &[], true);
                    connected.store(false, Ordering::Relaxed);
                    return Ok(());
                }
                _ => {}
            },
            Ok(None) => {}
            Err(_) => {
                connected.store(false, Ordering::Relaxed);
                return Err("WS STREAM DISCONNECTED".to_string());
            }
        }
    }
    let _ = write_ws_frame(&mut transport, OP_CLOSE, &[], true);
    connected.store(false, Ordering::Relaxed);
    Ok(())
}

fn find_tailscale_bin() -> Option<&'static str> {
    let candidates = [
        "tailscale",
        "/usr/local/bin/tailscale",
        "/opt/homebrew/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ];
    candidates.into_iter().find(|&bin| {
        Command::new(bin)
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Exposes `http://127.0.0.1:<local_ws_port>` on the public internet via
/// `tailscale funnel --yes --bg --https=443 --set-path=<path>`.
///
/// Bounded by a 4-second timeout so calling it never hangs if Funnel is not yet
/// enabled on the tailnet (in which case the Tailscale CLI prints an admin
/// activation URL and waits indefinitely). Returns `Err` containing that URL
/// when activation is required.
pub fn start_tailscale_funnel(
    local_ws_port: u16,
    path: &str,
    self_dns: &str,
) -> Result<String, String> {
    let bin = find_tailscale_bin().ok_or_else(|| "TAILSCALE CLI NOT FOUND".to_string())?;
    let clean_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let target = format!("http://127.0.0.1:{local_ws_port}");
    let mut child = Command::new(bin)
        .args([
            "funnel",
            "--yes",
            "--bg",
            "--https=443",
            &format!("--set-path={clean_path}"),
            &target,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("FUNNEL LAUNCH FAILED: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut finished_status = None;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                finished_status = Some(status);
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("FUNNEL WAIT FAILED: {e}"));
            }
        }
    }

    if finished_status.is_none() {
        let _ = child.kill();
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("FUNNEL OUTPUT FAILED: {e}"))?;

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !finished_status.is_some_and(|s| s.success()) {
        if let Some(url) = extract_https_url(&combined) {
            let _ = super::tailscale::copy_to_clipboard(url);
            return Err(format!("ENABLE FUNNEL IN BROWSER (URL COPIED): {url}"));
        }
        let msg = combined
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("ENABLE FUNNEL IN TAILSCALE ADMIN ACL")
            .trim();
        return Err(format!("FUNNEL ERROR: {msg}"));
    }

    let dns = self_dns.trim_end_matches('.');
    if dns.is_empty() {
        return Err("TAILSCALE MAGICDNS NAME UNAVAILABLE".to_string());
    }
    Ok(format!("wss://{dns}{clean_path}"))
}

fn extract_https_url(text: &str) -> Option<&str> {
    text.split_whitespace()
        .find(|tok| tok.starts_with("https://"))
}

/// Turns off the Tailscale Funnel path previously published by [`start_tailscale_funnel`].
/// Spawns in a detached background thread so callers (including `Drop`) never block.
pub fn stop_tailscale_funnel(path: &str) {
    let Some(bin) = find_tailscale_bin() else {
        return;
    };
    let clean_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let _ = thread::spawn(move || {
        let Ok(mut child) = Command::new(bin)
            .args([
                "funnel",
                "--yes",
                "--https=443",
                &format!("--set-path={clean_path}"),
                "off",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
    });
}
