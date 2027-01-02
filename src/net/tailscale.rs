//! Native Tailscale (Tailnet) discovery, Room Code encoding/decoding,
//! MagicDNS/hostname resolution, and clipboard helpers (zero extra crates).
//!
//! Works alongside [`super::UdpNetPeer`]:
//! - Tailscale provides WireGuard NAT traversal + automatic DERP relay fallback
//!   for UDP traffic (`100.64.0.0/10`) without port forwarding or a custom VPS.
//! - Because UDP broadcast (`255.255.255.255`) does not cross L3 WireGuard
//!   tunnels, [`TailscaleInfo::probe`] discovers online Tailnet peers via the
//!   local `tailscale status --json` CLI and supplies unicast probe targets to
//!   [`super::UdpNetPeer::set_probe_targets`].
//! - Compact Crockford Base32 Room Codes (`XXXX-XXXX` for the default port,
//!   `XXXX-XXXX-XXXX` for custom ports) carry an 8-bit checksum so typos are
//!   caught immediately before sending packets.

#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
#[cfg(not(target_arch = "wasm32"))]
use std::process::{Command, Stdio};

use crate::json::{JsonValue, parse_json};

const BASE32_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// One remote node reported by `tailscale status --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscalePeer {
    pub host_name: String,
    pub dns_name: String,
    pub ipv4: Ipv4Addr,
    pub online: bool,
    pub active: bool,
    pub relay: String,
}

/// Local Tailscale daemon status and discovered Tailnet peers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TailscaleInfo {
    pub running: bool,
    pub self_ip: Option<Ipv4Addr>,
    pub self_dns: String,
    pub self_host: String,
    pub self_relay: String,
    pub peers: Vec<TailscalePeer>,
}

impl TailscaleInfo {
    /// Queries the local Tailscale CLI (`tailscale status --json`).
    /// Never panics: returns `TailscaleInfo::default()` (`running: false`) if
    /// Tailscale is not installed, stopped, logged out, or running on `wasm32`.
    pub fn probe() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self::default()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let candidates = [
                "tailscale",
                "/usr/local/bin/tailscale",
                "/opt/homebrew/bin/tailscale",
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            ];
            for bin in candidates {
                let Ok(out) = Command::new(bin)
                    .args(["status", "--json"])
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                else {
                    continue;
                };
                if !out.status.success() {
                    continue;
                }
                if let Ok(text) = String::from_utf8(out.stdout)
                    && let Ok(info) = Self::parse_status_json(&text)
                {
                    return info;
                }
            }
            Self::default()
        }
    }

    /// Parses the JSON output of `tailscale status --json`.
    pub fn parse_status_json(json: &str) -> Result<Self, String> {
        let root = parse_json(json).map_err(|e| format!("tailscale json parse failed: {e:?}"))?;
        let state = root
            .get("BackendState")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let running = state == "Running";

        let self_node = root.get("Self");
        let self_ip = self_node.and_then(extract_first_ipv4);
        let self_dns = self_node
            .and_then(|n| n.get("DNSName"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim_end_matches('.')
            .to_string();
        let self_host = self_node
            .and_then(|n| n.get("HostName"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        let self_relay = self_node
            .and_then(|n| n.get("Relay"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();

        let mut peers = Vec::new();
        if let Some(peer_map) = root.get("Peer").and_then(JsonValue::as_object) {
            for node in peer_map.values() {
                let Some(ipv4) = extract_first_ipv4(node) else {
                    continue;
                };
                let host_name = node
                    .get("HostName")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let dns_name = node
                    .get("DNSName")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim_end_matches('.')
                    .to_string();
                let online = node
                    .get("Online")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let active = node
                    .get("Active")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let relay = node
                    .get("Relay")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                peers.push(TailscalePeer {
                    host_name,
                    dns_name,
                    ipv4,
                    online,
                    active,
                    relay,
                });
            }
        }
        peers.sort_by(|a, b| b.online.cmp(&a.online).then(a.host_name.cmp(&b.host_name)));

        Ok(Self {
            running: running && self_ip.is_some(),
            self_ip,
            self_dns,
            self_host,
            self_relay,
            peers,
        })
    }

    /// Number of currently online remote peers in the Tailnet.
    pub fn online_peer_count(&self) -> usize {
        self.peers.iter().filter(|p| p.online).count()
    }

    /// Returns unicast UDP discovery probe targets (`ip:game_port`) for all
    /// online Tailnet peers (plus our own Tailscale IP so local two-window
    /// Tailscale testing discovers itself cleanly).
    pub fn online_probe_addrs(&self, game_port: u16) -> Vec<SocketAddr> {
        if !self.running {
            return Vec::new();
        }
        let mut addrs = Vec::with_capacity(self.peers.len() + 1);
        for peer in &self.peers {
            if peer.online {
                addrs.push(SocketAddr::new(IpAddr::V4(peer.ipv4), game_port));
            }
        }
        if let Some(ip) = self.self_ip {
            let own = SocketAddr::new(IpAddr::V4(ip), game_port);
            if !addrs.contains(&own) {
                addrs.push(own);
            }
        }
        addrs
    }

    /// Compact Room Code for our Tailscale IPv4 + `port` (`XXXX-XXXX` when
    /// `port == default_port`, otherwise `XXXX-XXXX-XXXX`).
    pub fn host_room_code(&self, port: u16, default_port: u16) -> Option<String> {
        let ip = self.self_ip?;
        Some(encode_room_code(ip, port, default_port))
    }

    /// Friendly display label for our Tailscale endpoint (e.g. `100.64.1.2:7777`).
    pub fn host_endpoint(&self, port: u16) -> Option<String> {
        self.self_ip.map(|ip| format!("{ip}:{port}"))
    }
}

fn extract_first_ipv4(node: &JsonValue) -> Option<Ipv4Addr> {
    let arr = node.get("TailscaleIPs")?.as_array()?;
    for item in arr {
        if let Some(s) = item.as_str()
            && let Ok(ip) = s.parse::<Ipv4Addr>()
        {
            return Some(ip);
        }
    }
    None
}

/// Returns `true` if `ip` is in the Tailscale CGNAT range (`100.64.0.0/10`, RFC 6598).
pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (b & 0xC0) == 64
}

/// Returns `true` if `addr` is a Tailscale IPv4 address (`100.64.0.0/10`).
pub fn is_tailscale_addr(addr: SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(ip) => is_tailscale_ipv4(ip),
        IpAddr::V6(_) => false,
    }
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc: u8 = 0x5A;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn encode_base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in bytes {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1F) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1F) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

fn decode_base32_char(ch: char) -> Option<u8> {
    let upper = match ch.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        other => other,
    };
    BASE32_ALPHABET
        .iter()
        .position(|&b| b as char == upper)
        .map(|i| i as u8)
}

fn decode_base32(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for ch in s.chars() {
        let val = decode_base32_char(ch)?;
        acc = (acc << 5) | val as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Encodes an IPv4 + UDP port into a checksummed Crockford Base32 Room Code:
/// - `XXXX-XXXX` (8 chars) when `port == default_port`
/// - `XXXX-XXXX-XXXX` (12 chars) for any custom port.
pub fn encode_room_code(ip: Ipv4Addr, port: u16, default_port: u16) -> String {
    let oct = ip.octets();
    if port == default_port {
        let raw = [oct[0], oct[1], oct[2], oct[3], crc8(&oct)];
        let b32 = encode_base32(&raw);
        format!("{}-{}", &b32[0..4], &b32[4..8])
    } else {
        let p = port.to_be_bytes();
        let payload = [oct[0], oct[1], oct[2], oct[3], p[0], p[1]];
        let raw = [
            payload[0],
            payload[1],
            payload[2],
            payload[3],
            payload[4],
            payload[5],
            crc8(&payload),
        ];
        let b32 = encode_base32(&raw);
        format!("{}-{}-{}", &b32[0..4], &b32[4..8], &b32[8..12])
    }
}

/// Decodes a Room Code produced by [`encode_room_code`] (hyphens/spaces and
/// case are ignored; `O->0` and `I/L->1` are tolerated).
pub fn decode_room_code(code: &str, default_port: u16) -> Option<SocketAddr> {
    let clean: String = code
        .trim()
        .chars()
        .filter(|c| *c != '-' && !c.is_ascii_whitespace())
        .collect();
    if clean.len() == 8 {
        let bytes = decode_base32(&clean)?;
        if bytes.len() != 5 {
            return None;
        }
        let oct = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if crc8(&oct) != bytes[4] {
            return None;
        }
        Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::from(oct)),
            default_port,
        ))
    } else if clean.len() == 12 {
        let bytes = decode_base32(&clean)?;
        if bytes.len() < 7 {
            return None;
        }
        let payload = [bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]];
        if crc8(&payload) != bytes[6] {
            return None;
        }
        let ip = Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]);
        let port = u16::from_be_bytes([bytes[4], bytes[5]]);
        Some(SocketAddr::new(IpAddr::V4(ip), port))
    } else {
        None
    }
}

/// Resolves a user-supplied destination into a UDP `SocketAddr`.
///
/// Accepts (in order):
/// 1. Checksummed Room Code (`XXXX-XXXX` or `XXXX-XXXX-XXXX`).
/// 2. Direct IPv4/IPv6 with optional port (`100.64.1.2:7777`, `100.64.1.2`).
/// 3. Hostname or Tailscale MagicDNS name with optional port
///    (`macbook.tail1234.ts.net`, `macbook.tail1234.ts.net:7777`), preferring IPv4.
pub fn resolve_connect_addr(input: &str, default_port: u16) -> Result<SocketAddr, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("EMPTY ADDRESS OR ROOM CODE".to_string());
    }

    // 1. Room Code (no dots/colons, 8 or 12 Base32 chars after stripping '-').
    if !trimmed.contains('.') && !trimmed.contains(':') {
        if let Some(addr) = decode_room_code(trimmed, default_port) {
            return Ok(addr);
        }
        let clean_len = trimmed
            .chars()
            .filter(|c| *c != '-' && !c.is_ascii_whitespace())
            .count();
        if (clean_len == 8 || clean_len == 12) && trimmed.contains('-') {
            return Err(format!("INVALID ROOM CODE: {trimmed}"));
        }
    }

    // 2. Direct SocketAddr or bare IpAddr.
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, default_port));
    }

    // 3. Hostname / Tailscale MagicDNS resolution.
    let with_port = if trimmed.contains(':') {
        trimmed.to_string()
    } else {
        format!("{trimmed}:{default_port}")
    };
    let addrs: Vec<SocketAddr> = with_port
        .to_socket_addrs()
        .map_err(|_| format!("CANNOT RESOLVE: {trimmed}"))?
        .collect();
    addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.into_iter().next())
        .ok_or_else(|| format!("NO ADDRESS FOR: {trimmed}"))
}

#[cfg(target_arch = "wasm32")]
std::thread_local! {
    static WASM_PASTE_BUF: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Feeds text captured from a browser DOM `paste` event into
/// [`paste_from_clipboard`] on `wasm32` (no-op on native targets).
pub fn push_wasm_paste(text: &str) {
    #[cfg(target_arch = "wasm32")]
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            WASM_PASTE_BUF.with(|buf| {
                *buf.borrow_mut() = Some(trimmed.to_string());
            });
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = text;
    }
}

/// Copies `text` to the OS clipboard (`pbcopy` on macOS, `wl-copy`/`xclip` on Linux).
pub fn copy_to_clipboard(text: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = text;
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("pbcopy", &[])]
        } else {
            &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
        };
        for &(bin, args) in candidates {
            let Ok(mut child) = Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                continue;
            };
            let wrote = match child.stdin.take() {
                Some(mut stdin) => stdin.write_all(text.as_bytes()).is_ok(),
                None => false,
            };
            if wrote && child.wait().is_ok_and(|s| s.success()) {
                return true;
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        false
    }
}

/// Reads plain UTF-8 text from the OS clipboard (`pbpaste` on macOS, `wl-paste`/`xclip` on Linux)
/// or drains the latest browser DOM `paste` payload pushed via [`push_wasm_paste`] on `wasm32`.
pub fn paste_from_clipboard() -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        WASM_PASTE_BUF.with(|buf| buf.borrow_mut().take())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
            &[("pbpaste", &[])]
        } else {
            &[
                ("wl-paste", &["-n"]),
                ("xclip", &["-o", "-selection", "clipboard"]),
            ]
        };
        for &(bin, args) in candidates {
            let Ok(out) = Command::new(bin)
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            else {
                continue;
            };
            if out.status.success()
                && let Ok(text) = String::from_utf8(out.stdout)
            {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }
}
