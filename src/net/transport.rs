//! Non-blocking UDP transport with reliable/unreliable channels, MTU chunking,
//! `SessionId` filtering, ping keepalive, and LAN broadcast discovery.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
#[cfg(not(target_arch = "wasm32"))]
use std::net::UdpSocket;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use crate::input::MAX_LOCAL_PLAYERS;

use super::cloud_relay::{
    RELAY_BROADCAST_SLOT, RelaySocket, addr_to_relay_slot, relay_slot_to_addr,
};
use super::interp::PingTracker;
use super::lobby::{NetRole, PeerId, RoomAnnouncement};
use super::wire::{Channel, MAX_CHUNK_PAYLOAD, PacketFrame, WireReader, WireWriter};

/// Default UDP gameplay port.
pub const DEFAULT_GAME_PORT: u16 = 7777;
/// Default UDP broadcast discovery port for LAN room listing.
pub const DEFAULT_DISCOVERY_PORT: u16 = 47777;
const RETRANSMIT_INTERVAL: f64 = 0.10;
const PING_INTERVAL: f64 = 1.0;
const PEER_TIMEOUT: f64 = 10.0;
const HELLO_TIMEOUT: f64 = 8.0;
const LAN_BEACON_INTERVAL: f64 = 1.0;
const LAN_ROOM_TTL: f64 = 4.0;

/// High-level events produced by [`UdpNetPeer::poll`].
#[derive(Debug, Clone)]
pub enum NetEvent {
    PeerConnected {
        peer: PeerId,
        name: String,
    },
    PeerDisconnected {
        peer: PeerId,
        reason: String,
    },
    ConnectedToHost {
        assigned_peer: PeerId,
        session_id: u8,
    },
    ReliableMessage {
        from: PeerId,
        session_id: u8,
        payload: Vec<u8>,
    },
    UnreliableMessage {
        from: PeerId,
        session_id: u8,
        payload: Vec<u8>,
    },
}

#[derive(Debug, Clone)]
struct PendingReliable {
    to: SocketAddr,
    frame_bytes: Vec<u8>,
    last_sent: f64,
    attempts: u16,
}

#[derive(Debug, Clone)]
struct ChunkAssembly {
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    session_id: u8,
    created_at: f64,
}

#[derive(Debug, Clone)]
struct RemotePeer {
    addr: SocketAddr,
    name: String,
    ping: PingTracker,
    tx_reliable_seq: u32,
    rx_next_reliable_seq: u32,
    rx_reorder: BTreeMap<u32, (u8, Vec<u8>)>,
    assemblies: HashMap<u32, ChunkAssembly>,
}

/// Underlying packet socket abstraction: non-blocking UDP on native targets,
/// native browser `web_sys::WebSocket` on `wasm32`, or cross-platform batched
/// Cloudflare Durable Object `wss://` relay (`Relay`).
enum PacketSocket {
    #[cfg(not(target_arch = "wasm32"))]
    Udp(UdpSocket),
    #[cfg(target_arch = "wasm32")]
    WasmWs(super::wasm_ws::WasmWsClient),
    Relay(RelaySocket),
}

impl PacketSocket {
    fn send_to(&self, data: &[u8], addr: SocketAddr) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Udp(sock) => {
                let _ = sock.send_to(data, addr);
            }
            #[cfg(target_arch = "wasm32")]
            Self::WasmWs(ws) => {
                let _ = addr;
                ws.send(data);
            }
            Self::Relay(relay) => {
                if let Some(slot) = addr_to_relay_slot(addr) {
                    relay.queue_frame(slot, data);
                }
            }
        }
    }

    fn recv_from(&self, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Udp(sock) => sock.recv_from(buf).ok(),
            #[cfg(target_arch = "wasm32")]
            Self::WasmWs(ws) => {
                let pkt = ws.try_recv()?;
                let n = pkt.len().min(buf.len());
                buf[..n].copy_from_slice(&pkt[..n]);
                Some((n, ws.peer_addr()))
            }
            Self::Relay(relay) => relay.recv_frame(buf),
        }
    }

    fn flush(&self) {
        if let Self::Relay(relay) = self {
            relay.flush();
        }
    }

    fn is_relay(&self) -> bool {
        matches!(self, Self::Relay(_))
    }

    fn is_ready_for_handshake(&self) -> bool {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Udp(_) => true,
            #[cfg(target_arch = "wasm32")]
            Self::WasmWs(ws) => ws.is_open(),
            Self::Relay(relay) => relay.is_open(),
        }
    }

    fn take_transport_disconnect(&self) -> Option<String> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Udp(_) => None,
            #[cfg(target_arch = "wasm32")]
            Self::WasmWs(ws) => ws.take_closed_reason(),
            Self::Relay(relay) => relay.take_closed_reason(),
        }
    }
}

/// Non-blocking Host or Client peer (UDP on native, browser `WebSocket` on `wasm32`)
/// with LAN discovery, reliable/unreliable channels, MTU chunking, and RTT tracking.
pub struct UdpNetPeer {
    role: NetRole,
    socket: PacketSocket,
    #[cfg(not(target_arch = "wasm32"))]
    discovery_socket: Option<UdpSocket>,
    local_addr: SocketAddr,
    my_peer_id: PeerId,
    local_name: String,
    session_id: u8,
    next_seq: u32,
    peers_by_id: HashMap<PeerId, RemotePeer>,
    addr_to_peer: HashMap<SocketAddr, PeerId>,
    pending_reliable: HashMap<(SocketAddr, u32, u16), PendingReliable>,
    /// Client-side host address while connecting / connected.
    host_addr: Option<SocketAddr>,
    client_connected: bool,
    hello_started_at: Option<f64>,
    last_hello_sent: f64,
    /// Host-side LAN beacon state.
    beacon_meta: Option<(String, String, u8, bool)>,
    last_beacon_sent: f64,
    /// Unicast probe targets (e.g. Tailscale peers) queried periodically by browsers.
    probe_targets: Vec<SocketAddr>,
    last_probe_sent: f64,
    /// Discovered LAN & Tailscale rooms (Client / Browser).
    lan_rooms: Vec<RoomAnnouncement>,
    recv_buf: Vec<u8>,
}

impl UdpNetPeer {
    /// Starts hosting a UDP session on `0.0.0.0:<port>` (pass `0` for ephemeral port).
    pub fn host(
        port: u16,
        room_name: impl Into<String>,
        local_name: impl Into<String>,
    ) -> io::Result<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (port, room_name.into(), local_name.into());
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "HOSTING REQUIRES DESKTOP BUILD",
            ))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
            let socket = UdpSocket::bind(bind_addr)?;
            socket.set_nonblocking(true)?;
            let _ = socket.set_broadcast(true);
            let local_addr = socket.local_addr()?;
            Ok(Self {
                role: NetRole::Host,
                socket: PacketSocket::Udp(socket),
                discovery_socket: None,
                local_addr,
                my_peer_id: PeerId::HOST,
                local_name: local_name.into(),
                session_id: 1,
                next_seq: 1,
                peers_by_id: HashMap::new(),
                addr_to_peer: HashMap::new(),
                pending_reliable: HashMap::new(),
                host_addr: None,
                client_connected: false,
                hello_started_at: None,
                last_hello_sent: -10.0,
                beacon_meta: Some((room_name.into(), "CAMPAIGN".to_string(), 1, false)),
                last_beacon_sent: -10.0,
                probe_targets: Vec::new(),
                last_probe_sent: -10.0,
                lan_rooms: Vec::new(),
                recv_buf: vec![0u8; 2048],
            })
        }
    }

    /// Connects as a Client to `host_addr` (binds an ephemeral local UDP port).
    pub fn connect(host_addr: SocketAddr, local_name: impl Into<String>) -> io::Result<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (host_addr, local_name.into());
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "BROWSER REQUIRES WSS:// URL",
            ))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
            let socket = UdpSocket::bind(bind_addr)?;
            socket.set_nonblocking(true)?;
            let local_addr = socket.local_addr()?;
            Ok(Self {
                role: NetRole::Client,
                socket: PacketSocket::Udp(socket),
                discovery_socket: None,
                local_addr,
                my_peer_id: PeerId(0),
                local_name: local_name.into(),
                session_id: 0,
                next_seq: 1,
                peers_by_id: HashMap::new(),
                addr_to_peer: HashMap::new(),
                pending_reliable: HashMap::new(),
                host_addr: Some(host_addr),
                client_connected: false,
                hello_started_at: None,
                last_hello_sent: -10.0,
                beacon_meta: None,
                last_beacon_sent: -10.0,
                probe_targets: Vec::new(),
                last_probe_sent: -10.0,
                lan_rooms: Vec::new(),
                recv_buf: vec![0u8; 2048],
            })
        }
    }

    /// Hosts a room through a Cloudflare Durable Object `wss://` relay (`?role=host`).
    /// Works identically on both Desktop (`rustls` + Bearer token) and Browser WASM
    /// (same-origin `HttpOnly` cookie), allowing Browser <-> Browser and Desktop <-> Browser hosting.
    pub fn host_cloud_relay(
        relay_url: &str,
        bearer_token: Option<&str>,
        room_name: impl Into<String>,
        local_name: impl Into<String>,
    ) -> Result<Self, String> {
        let relay = RelaySocket::connect(relay_url, bearer_token)?;
        let local_addr = relay_slot_to_addr(0);
        Ok(Self {
            role: NetRole::Host,
            socket: PacketSocket::Relay(relay),
            #[cfg(not(target_arch = "wasm32"))]
            discovery_socket: None,
            local_addr,
            my_peer_id: PeerId::HOST,
            local_name: local_name.into(),
            session_id: 1,
            next_seq: 1,
            peers_by_id: HashMap::new(),
            addr_to_peer: HashMap::new(),
            pending_reliable: HashMap::new(),
            host_addr: None,
            client_connected: false,
            hello_started_at: None,
            last_hello_sent: -10.0,
            beacon_meta: Some((room_name.into(), "CAMPAIGN".to_string(), 1, false)),
            last_beacon_sent: -10.0,
            probe_targets: Vec::new(),
            last_probe_sent: -10.0,
            lan_rooms: Vec::new(),
            recv_buf: vec![0u8; 2048],
        })
    }

    /// Joins a room hosted on a Cloudflare Durable Object `wss://` relay (`?role=client`).
    /// Works identically on Desktop and Browser WASM.
    pub fn connect_cloud_relay(
        relay_url: &str,
        bearer_token: Option<&str>,
        local_name: impl Into<String>,
    ) -> Result<Self, String> {
        let relay = RelaySocket::connect(relay_url, bearer_token)?;
        let host_addr = relay_slot_to_addr(0);
        Ok(Self {
            role: NetRole::Client,
            socket: PacketSocket::Relay(relay),
            #[cfg(not(target_arch = "wasm32"))]
            discovery_socket: None,
            local_addr: host_addr,
            my_peer_id: PeerId(0),
            local_name: local_name.into(),
            session_id: 0,
            next_seq: 1,
            peers_by_id: HashMap::new(),
            addr_to_peer: HashMap::new(),
            pending_reliable: HashMap::new(),
            host_addr: Some(host_addr),
            client_connected: false,
            hello_started_at: None,
            last_hello_sent: -10.0,
            beacon_meta: None,
            last_beacon_sent: -10.0,
            probe_targets: Vec::new(),
            last_probe_sent: -10.0,
            lan_rooms: Vec::new(),
            recv_buf: vec![0u8; 2048],
        })
    }

    /// Connects as a Client directly over a browser `web_sys::WebSocket` (`wss://` / `ws://`)
    /// on `wasm32`, carrying the exact same binary `PacketFrame` protocol as [`super::WsHostBridge`].
    pub fn connect_ws(url: &str, local_name: impl Into<String>) -> Result<Self, String> {
        #[cfg(target_arch = "wasm32")]
        {
            let ws = super::wasm_ws::WasmWsClient::connect(url)?;
            let peer_addr = ws.peer_addr();
            Ok(Self {
                role: NetRole::Client,
                socket: PacketSocket::WasmWs(ws),
                local_addr: peer_addr,
                my_peer_id: PeerId(0),
                local_name: local_name.into(),
                session_id: 0,
                next_seq: 1,
                peers_by_id: HashMap::new(),
                addr_to_peer: HashMap::new(),
                pending_reliable: HashMap::new(),
                host_addr: Some(peer_addr),
                client_connected: false,
                hello_started_at: None,
                last_hello_sent: -10.0,
                beacon_meta: None,
                last_beacon_sent: -10.0,
                probe_targets: Vec::new(),
                last_probe_sent: -10.0,
                lan_rooms: Vec::new(),
                recv_buf: vec![0u8; 2048],
            })
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (url, local_name.into());
            Err("USE WsClientBridge + UdpNetPeer::connect ON NATIVE".to_string())
        }
    }

    /// Opens a lightweight LAN browser listening for host beacons on `discovery_port`.
    pub fn lan_browser(discovery_port: u16) -> io::Result<Self> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = discovery_port;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "LAN SCAN UNAVAILABLE IN BROWSER (USE WSS:// URL)",
            ))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))?;
            socket.set_nonblocking(true)?;
            let _ = socket.set_broadcast(true);
            let local_addr = socket.local_addr()?;
            let discovery_socket = UdpSocket::bind(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                discovery_port,
            ))
            .ok();
            if let Some(ref ds) = discovery_socket {
                let _ = ds.set_nonblocking(true);
            }
            Ok(Self {
                role: NetRole::Offline,
                socket: PacketSocket::Udp(socket),
                discovery_socket,
                local_addr,
                my_peer_id: PeerId(0),
                local_name: String::new(),
                session_id: 0,
                next_seq: 1,
                peers_by_id: HashMap::new(),
                addr_to_peer: HashMap::new(),
                pending_reliable: HashMap::new(),
                host_addr: None,
                client_connected: false,
                hello_started_at: None,
                last_hello_sent: -10.0,
                beacon_meta: None,
                last_beacon_sent: -10.0,
                probe_targets: Vec::new(),
                last_probe_sent: -10.0,
                lan_rooms: Vec::new(),
                recv_buf: vec![0u8; 2048],
            })
        }
    }

    pub fn role(&self) -> NetRole {
        self.role
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn my_peer_id(&self) -> PeerId {
        self.my_peer_id
    }

    pub fn is_connected(&self) -> bool {
        match self.role {
            NetRole::Host => self.socket.is_ready_for_handshake(),
            NetRole::Client => self.client_connected,
            NetRole::Offline => false,
        }
    }

    /// Returns `true` when this peer uses the batched Cloudflare Durable Object relay.
    pub fn is_cloud_relay(&self) -> bool {
        self.socket.is_relay()
    }

    /// Flushes any batched outbound frames on a Cloud Relay peer into a single
    /// binary WebSocket message (no-op for direct UDP / raw WebSocket peers).
    pub fn flush(&self) {
        self.socket.flush();
    }

    pub fn session_id(&self) -> u8 {
        self.session_id
    }

    /// Increments the session ID (`Connect.GetIncrementedSessionID`) on level transitions.
    pub fn bump_session_id(&mut self) -> u8 {
        self.session_id = self.session_id.wrapping_add(1).max(1);
        self.session_id
    }

    pub fn set_session_id(&mut self, sid: u8) {
        self.session_id = sid;
    }

    pub fn update_lan_beacon(
        &mut self,
        room_name: &str,
        mode_tag: &str,
        player_count: u8,
        in_game: bool,
    ) {
        self.beacon_meta = Some((
            room_name.to_string(),
            mode_tag.to_string(),
            player_count,
            in_game,
        ));
    }

    pub fn lan_rooms(&self) -> &[RoomAnnouncement] {
        &self.lan_rooms
    }

    /// Sets unicast UDP discovery probe targets (e.g., Tailscale Tailnet peer
    /// `ip:game_port` endpoints) that a browser periodically probes with
    /// `Channel::LanProbe` so hosts behind L3 VPN tunnels appear alongside LAN rooms.
    pub fn set_probe_targets(&mut self, targets: Vec<SocketAddr>) {
        self.probe_targets = targets;
        self.last_probe_sent = -10.0;
    }

    pub fn connected_peers(&self) -> Vec<PeerId> {
        let mut ids: Vec<PeerId> = self.peers_by_id.keys().copied().collect();
        ids.sort();
        ids
    }

    pub fn peer_rtt_ms(&self, peer: PeerId) -> u16 {
        self.peers_by_id
            .get(&peer)
            .map_or(0, |p| p.ping.rtt_ms.round().clamp(0.0, 9999.0) as u16)
    }

    pub fn peer_name(&self, peer: PeerId) -> Option<&str> {
        self.peers_by_id.get(&peer).map(|p| p.name.as_str())
    }

    /// Sends a graceful `Bye` notice to all connected peers.
    pub fn disconnect(&mut self) {
        let frame = PacketFrame {
            channel: Channel::Bye,
            session_id: self.session_id,
            ignore_session: true,
            seq: self.alloc_seq(),
            chunk_idx: 0,
            chunk_total: 1,
            payload: Vec::new(),
        }
        .encode();
        for peer in self.peers_by_id.values() {
            self.socket.send_to(&frame, peer.addr);
        }
        if let Some(addr) = self.host_addr {
            self.socket.send_to(&frame, addr);
        }
        self.socket.flush();
        self.peers_by_id.clear();
        self.addr_to_peer.clear();
        self.pending_reliable.clear();
        self.client_connected = false;
    }

    /// Sends an unreliable datagram (dropped if > `MAX_CHUNK_PAYLOAD`).
    pub fn send_unreliable(&mut self, target: PeerId, payload: &[u8], ignore_session: bool) {
        if payload.len() > MAX_CHUNK_PAYLOAD {
            return;
        }
        let Some(addr) = self.target_addr(target) else {
            return;
        };
        let frame = PacketFrame {
            channel: Channel::Unreliable,
            session_id: self.session_id,
            ignore_session,
            seq: self.alloc_seq(),
            chunk_idx: 0,
            chunk_total: 1,
            payload: payload.to_vec(),
        }
        .encode();
        self.socket.send_to(&frame, addr);
    }

    /// Broadcasts an unreliable datagram to all connected remote peers.
    pub fn broadcast_unreliable(&mut self, payload: &[u8], ignore_session: bool) {
        if payload.len() > MAX_CHUNK_PAYLOAD || self.peers_by_id.is_empty() {
            return;
        }
        if self.socket.is_relay() && self.role == NetRole::Host {
            let frame = PacketFrame {
                channel: Channel::Unreliable,
                session_id: self.session_id,
                ignore_session,
                seq: self.alloc_seq(),
                chunk_idx: 0,
                chunk_total: 1,
                payload: payload.to_vec(),
            }
            .encode();
            self.socket
                .send_to(&frame, relay_slot_to_addr(RELAY_BROADCAST_SLOT));
            return;
        }
        let peers = self.connected_peers();
        for p in peers {
            self.send_unreliable(p, payload, ignore_session);
        }
    }

    /// Sends a reliable message (automatically split into MTU-safe chunks if needed)
    /// with strict per-peer FIFO ordering.
    pub fn send_reliable(
        &mut self,
        target: PeerId,
        payload: &[u8],
        ignore_session: bool,
        now: f64,
    ) {
        let (addr, seq) = match self.peers_by_id.get_mut(&target) {
            Some(peer) => {
                let s = peer.tx_reliable_seq;
                peer.tx_reliable_seq = peer.tx_reliable_seq.wrapping_add(1).max(1);
                (peer.addr, s)
            }
            None => return,
        };
        let chunks: Vec<&[u8]> = if payload.is_empty() {
            vec![&[]]
        } else {
            payload.chunks(MAX_CHUNK_PAYLOAD).collect()
        };
        let total = chunks.len() as u16;
        for (idx, chunk) in chunks.into_iter().enumerate() {
            let frame_bytes = PacketFrame {
                channel: Channel::Reliable,
                session_id: self.session_id,
                ignore_session,
                seq,
                chunk_idx: idx as u16,
                chunk_total: total,
                payload: chunk.to_vec(),
            }
            .encode();
            self.socket.send_to(&frame_bytes, addr);
            self.pending_reliable.insert(
                (addr, seq, idx as u16),
                PendingReliable {
                    to: addr,
                    frame_bytes,
                    last_sent: now,
                    attempts: 1,
                },
            );
        }
    }

    /// Broadcasts a reliable message to all connected remote peers.
    pub fn broadcast_reliable(&mut self, payload: &[u8], ignore_session: bool, now: f64) {
        let peers = self.connected_peers();
        for p in peers {
            self.send_reliable(p, payload, ignore_session, now);
        }
    }

    /// Polls incoming packets, drives reliable retransmits, heartbeats,
    /// disconnect timeouts, and LAN beacons.
    pub fn poll(&mut self, now: f64) -> Vec<NetEvent> {
        let mut events = Vec::new();

        // 0. Check for transport-level disconnects (e.g., browser WebSocket or Cloud Relay close).
        if let Some(reason) = self.socket.take_transport_disconnect() {
            if self.role == NetRole::Client || self.role == NetRole::Host {
                self.client_connected = false;
                self.host_addr = None;
                self.hello_started_at = None;
                self.peers_by_id.clear();
                self.addr_to_peer.clear();
                self.pending_reliable.clear();
                events.push(NetEvent::PeerDisconnected {
                    peer: PeerId::HOST,
                    reason,
                });
            }
            return events;
        }

        // 1. Client handshake retry while awaiting `Welcome` (with bounded timeout).
        if self.role == NetRole::Client
            && !self.client_connected
            && let Some(host_addr) = self.host_addr
        {
            let started = *self.hello_started_at.get_or_insert(now);
            if now - started >= HELLO_TIMEOUT {
                self.host_addr = None;
                self.hello_started_at = None;
                events.push(NetEvent::PeerDisconnected {
                    peer: PeerId::HOST,
                    reason: "connection timed out".to_string(),
                });
            } else if self.socket.is_ready_for_handshake() && now - self.last_hello_sent >= 0.35 {
                self.last_hello_sent = now;
                let mut w = WireWriter::with_capacity(32);
                w.write_str(&self.local_name);
                let frame = PacketFrame {
                    channel: Channel::Hello,
                    session_id: 0,
                    ignore_session: true,
                    seq: self.alloc_seq(),
                    chunk_idx: 0,
                    chunk_total: 1,
                    payload: w.into_bytes(),
                }
                .encode();
                self.socket.send_to(&frame, host_addr);
            }
        }

        // 2. Host LAN discovery broadcast (skipped on Cloud Relay hosts).
        if self.role == NetRole::Host
            && !self.socket.is_relay()
            && now - self.last_beacon_sent >= LAN_BEACON_INTERVAL
            && let Some((ref name, ref mode, count, in_game)) = self.beacon_meta
        {
            self.last_beacon_sent = now;
            let ann = RoomAnnouncement {
                host_addr: self.local_addr,
                game_port: self.local_addr.port(),
                room_name: name.clone(),
                mode_tag: mode.clone(),
                player_count: count,
                max_players: MAX_LOCAL_PLAYERS as u8,
                in_game,
                last_seen: now,
            };
            let frame = PacketFrame {
                channel: Channel::LanBeacon,
                session_id: self.session_id,
                ignore_session: true,
                seq: 0,
                chunk_idx: 0,
                chunk_total: 1,
                payload: ann.encode_beacon(),
            }
            .encode();
            let bcast = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), DEFAULT_DISCOVERY_PORT);
            self.socket.send_to(&frame, bcast);
            // Also send to loopback so two instances on the same Mac see each other!
            let loop_addr =
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_DISCOVERY_PORT);
            self.socket.send_to(&frame, loop_addr);
        }

        // 2b. Browser unicast discovery probes (e.g. Tailscale peers where broadcast is unavailable).
        if self.role == NetRole::Offline
            && !self.probe_targets.is_empty()
            && now - self.last_probe_sent >= LAN_BEACON_INTERVAL
        {
            self.last_probe_sent = now;
            let probe = PacketFrame {
                channel: Channel::LanProbe,
                session_id: 0,
                ignore_session: true,
                seq: 0,
                chunk_idx: 0,
                chunk_total: 1,
                payload: Vec::new(),
            }
            .encode();
            for &target in &self.probe_targets {
                self.socket.send_to(&probe, target);
            }
        }

        // 3. Drain discovery socket (if browsing LAN).
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(ref ds) = self.discovery_socket {
            let mut dbuf = [0u8; 512];
            while let Ok((len, sender)) = ds.recv_from(&mut dbuf) {
                if let Some(frame) = PacketFrame::decode(&dbuf[..len])
                    && frame.channel == Channel::LanBeacon
                    && let Some(ann) = RoomAnnouncement::decode_beacon(sender, &frame.payload, now)
                {
                    Self::record_room_announcement(&mut self.lan_rooms, ann);
                }
            }
        }
        if self.role == NetRole::Offline {
            self.lan_rooms.retain(|r| now - r.last_seen <= LAN_ROOM_TTL);
        }

        // 4. Drain main gameplay socket.
        let mut buf = [0u8; 2048];
        while let Some((len, sender)) = self.socket.recv_from(&mut buf) {
            self.recv_buf.clear();
            self.recv_buf.extend_from_slice(&buf[..len]);
            let Some(frame) = PacketFrame::decode(&self.recv_buf) else {
                continue;
            };
            self.handle_frame(sender, frame, now, &mut events);
        }

        // 5. Retransmit unacked reliable packets.
        for pending in self.pending_reliable.values_mut() {
            if now - pending.last_sent >= RETRANSMIT_INTERVAL {
                pending.last_sent = now;
                pending.attempts = pending.attempts.saturating_add(1);
                self.socket.send_to(&pending.frame_bytes, pending.to);
            }
        }
        // Drop orphaned reliable entries for disconnected peers, and disconnect any
        // peer whose reliable delivery exhausted its retry budget (prevents permanent
        // FIFO head-of-line deadlock while Ping/Pong keeps the link alive).
        let active_addrs: HashSet<SocketAddr> = self.peers_by_id.values().map(|p| p.addr).collect();
        let mut failed_addrs: Vec<SocketAddr> = Vec::new();
        self.pending_reliable.retain(|(addr, _, _), p| {
            if !active_addrs.contains(addr) {
                return false;
            }
            if p.attempts >= 100 {
                failed_addrs.push(*addr);
                return false;
            }
            true
        });
        for addr in failed_addrs {
            if let Some(pid) = self.addr_to_peer.remove(&addr) {
                self.peers_by_id.remove(&pid);
                if self.role == NetRole::Client && pid == PeerId::HOST {
                    self.client_connected = false;
                    self.host_addr = None;
                }
                events.push(NetEvent::PeerDisconnected {
                    peer: pid,
                    reason: "reliable delivery failed".to_string(),
                });
            }
        }

        // 6. Send periodic pings and check peer timeouts.
        let mut timed_out = Vec::new();
        let peer_ids: Vec<PeerId> = self.peers_by_id.keys().copied().collect();
        for pid in peer_ids {
            let Some(peer) = self.peers_by_id.get_mut(&pid) else {
                continue;
            };
            if peer.ping.is_timed_out(now, PEER_TIMEOUT) {
                timed_out.push(pid);
                continue;
            }
            if now - peer.ping.last_ping_sent >= PING_INTERVAL {
                peer.ping.last_ping_sent = now;
                let addr = peer.addr;
                let mut w = WireWriter::with_capacity(8);
                w.write_f64(now);
                let frame = PacketFrame {
                    channel: Channel::Ping,
                    session_id: self.session_id,
                    ignore_session: true,
                    seq: 0,
                    chunk_idx: 0,
                    chunk_total: 1,
                    payload: w.into_bytes(),
                }
                .encode();
                self.socket.send_to(&frame, addr);
            }
        }
        for pid in timed_out {
            if let Some(removed) = self.peers_by_id.remove(&pid) {
                self.addr_to_peer.remove(&removed.addr);
                if self.role == NetRole::Client && pid == PeerId::HOST {
                    self.client_connected = false;
                }
                events.push(NetEvent::PeerDisconnected {
                    peer: pid,
                    reason: "timed out".to_string(),
                });
            }
        }

        self.socket.flush();
        events
    }

    fn alloc_seq(&mut self) -> u32 {
        let s = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        s
    }

    fn target_addr(&self, target: PeerId) -> Option<SocketAddr> {
        self.peers_by_id.get(&target).map(|p| p.addr)
    }

    fn alloc_client_peer_id(&self) -> Option<PeerId> {
        (1..MAX_LOCAL_PLAYERS as u8)
            .map(PeerId)
            .find(|pid| !self.peers_by_id.contains_key(pid))
    }

    fn send_ack(&self, to: SocketAddr, seq: u32, chunk_idx: u16) {
        let frame = PacketFrame {
            channel: Channel::Ack,
            session_id: self.session_id,
            ignore_session: true,
            seq,
            chunk_idx,
            chunk_total: 1,
            payload: Vec::new(),
        }
        .encode();
        self.socket.send_to(&frame, to);
    }

    fn handle_frame(
        &mut self,
        sender: SocketAddr,
        frame: PacketFrame,
        now: f64,
        events: &mut Vec<NetEvent>,
    ) {
        match frame.channel {
            Channel::Hello => {
                if self.role != NetRole::Host {
                    return;
                }
                let name = WireReader::new(&frame.payload)
                    .read_str()
                    .unwrap_or_else(|| "Bro".to_string());
                let peer_id = if let Some(&existing) = self.addr_to_peer.get(&sender) {
                    if let Some(p) = self.peers_by_id.get_mut(&existing) {
                        p.ping.record_heard(now);
                    }
                    existing
                } else if let Some(pid) = self.alloc_client_peer_id() {
                    self.addr_to_peer.insert(sender, pid);
                    self.peers_by_id.insert(
                        pid,
                        RemotePeer {
                            addr: sender,
                            name: name.clone(),
                            ping: PingTracker::new(now),
                            tx_reliable_seq: 1,
                            rx_next_reliable_seq: 1,
                            rx_reorder: BTreeMap::new(),
                            assemblies: HashMap::new(),
                        },
                    );
                    events.push(NetEvent::PeerConnected { peer: pid, name });
                    pid
                } else {
                    let mut w = WireWriter::with_capacity(16);
                    w.write_str("ROOM FULL");
                    let reject = PacketFrame {
                        channel: Channel::Bye,
                        session_id: self.session_id,
                        ignore_session: true,
                        seq: self.alloc_seq(),
                        chunk_idx: 0,
                        chunk_total: 1,
                        payload: w.into_bytes(),
                    }
                    .encode();
                    self.socket.send_to(&reject, sender);
                    return;
                };
                let mut w = WireWriter::with_capacity(4);
                w.write_u8(peer_id.0);
                w.write_u8(self.session_id);
                let welcome = PacketFrame {
                    channel: Channel::Welcome,
                    session_id: self.session_id,
                    ignore_session: true,
                    seq: self.alloc_seq(),
                    chunk_idx: 0,
                    chunk_total: 1,
                    payload: w.into_bytes(),
                }
                .encode();
                self.socket.send_to(&welcome, sender);
            }
            Channel::Welcome => {
                if self.role != NetRole::Client || self.host_addr != Some(sender) {
                    return;
                }
                let mut r = WireReader::new(&frame.payload);
                let Some(assigned) = r.read_u8() else {
                    return;
                };
                let Some(sid) = r.read_u8() else {
                    return;
                };
                if !self.client_connected {
                    self.client_connected = true;
                    self.hello_started_at = None;
                    self.my_peer_id = PeerId(assigned);
                    self.session_id = sid;
                    self.addr_to_peer.insert(sender, PeerId::HOST);
                    self.peers_by_id.insert(
                        PeerId::HOST,
                        RemotePeer {
                            addr: sender,
                            name: "HOST".to_string(),
                            ping: PingTracker::new(now),
                            tx_reliable_seq: 1,
                            rx_next_reliable_seq: 1,
                            rx_reorder: BTreeMap::new(),
                            assemblies: HashMap::new(),
                        },
                    );
                    events.push(NetEvent::ConnectedToHost {
                        assigned_peer: self.my_peer_id,
                        session_id: sid,
                    });
                }
            }
            Channel::Ack => {
                self.pending_reliable
                    .remove(&(sender, frame.seq, frame.chunk_idx));
                if let Some(&pid) = self.addr_to_peer.get(&sender)
                    && let Some(peer) = self.peers_by_id.get_mut(&pid)
                {
                    peer.ping.record_heard(now);
                }
            }
            Channel::Ping => {
                if let Some(&pid) = self.addr_to_peer.get(&sender)
                    && let Some(peer) = self.peers_by_id.get_mut(&pid)
                {
                    peer.ping.record_heard(now);
                }
                let pong = PacketFrame {
                    channel: Channel::Pong,
                    session_id: self.session_id,
                    ignore_session: true,
                    seq: 0,
                    chunk_idx: 0,
                    chunk_total: 1,
                    payload: frame.payload,
                }
                .encode();
                self.socket.send_to(&pong, sender);
            }
            Channel::Pong => {
                if let Some(&pid) = self.addr_to_peer.get(&sender)
                    && let Some(peer) = self.peers_by_id.get_mut(&pid)
                    && let Some(sent_at) = WireReader::new(&frame.payload).read_f64()
                {
                    peer.ping.record_pong(sent_at, now);
                }
            }
            Channel::Bye => {
                let custom_reason = WireReader::new(&frame.payload)
                    .read_str()
                    .filter(|s| !s.is_empty());
                if let Some(pid) = self.addr_to_peer.remove(&sender) {
                    self.peers_by_id.remove(&pid);
                    if self.role == NetRole::Client && pid == PeerId::HOST {
                        self.client_connected = false;
                        self.host_addr = None;
                    }
                    events.push(NetEvent::PeerDisconnected {
                        peer: pid,
                        reason: custom_reason.unwrap_or_else(|| "left".to_string()),
                    });
                } else if self.role == NetRole::Client
                    && !self.client_connected
                    && self.host_addr == Some(sender)
                {
                    self.host_addr = None;
                    self.hello_started_at = None;
                    events.push(NetEvent::PeerDisconnected {
                        peer: PeerId::HOST,
                        reason: custom_reason.unwrap_or_else(|| "rejected".to_string()),
                    });
                }
            }
            Channel::Unreliable => {
                let Some(&pid) = self.addr_to_peer.get(&sender) else {
                    return;
                };
                if let Some(peer) = self.peers_by_id.get_mut(&pid) {
                    peer.ping.record_heard(now);
                }
                if !frame.ignore_session
                    && self.session_id != 0
                    && frame.session_id != self.session_id
                {
                    return;
                }
                events.push(NetEvent::UnreliableMessage {
                    from: pid,
                    session_id: frame.session_id,
                    payload: frame.payload,
                });
            }
            Channel::Reliable => {
                let Some(&pid) = self.addr_to_peer.get(&sender) else {
                    return;
                };
                // Always ACK immediately so sender stops retransmitting; strict FIFO
                // reordering below preserves every reliable message across session
                // transitions without ACK-and-drop data loss.
                self.send_ack(sender, frame.seq, frame.chunk_idx);
                let Some(peer) = self.peers_by_id.get_mut(&pid) else {
                    return;
                };
                peer.ping.record_heard(now);
                if frame.seq < peer.rx_next_reliable_seq || peer.rx_reorder.contains_key(&frame.seq)
                {
                    return;
                }
                let completed = if frame.chunk_total <= 1 {
                    Some((frame.session_id, frame.payload))
                } else {
                    let total = frame.chunk_total as usize;
                    let idx = frame.chunk_idx as usize;
                    if idx >= total {
                        return;
                    }
                    let asm = peer
                        .assemblies
                        .entry(frame.seq)
                        .or_insert_with(|| ChunkAssembly {
                            total,
                            parts: vec![None; total],
                            received: 0,
                            session_id: frame.session_id,
                            created_at: now,
                        });
                    if total != asm.total || idx >= asm.total {
                        return;
                    }
                    if asm.parts[idx].is_none() {
                        asm.parts[idx] = Some(frame.payload);
                        asm.received += 1;
                    }
                    let res = if asm.received == asm.total {
                        let done = peer.assemblies.remove(&frame.seq).unwrap();
                        let mut full = Vec::new();
                        for part in done.parts.into_iter().flatten() {
                            full.extend_from_slice(&part);
                        }
                        Some((done.session_id, full))
                    } else {
                        None
                    };
                    // Retain pending multi-chunk assemblies for `seq >= rx_next_reliable_seq`
                    // so ACKed chunks are never evicted while awaiting remaining chunks.
                    let next_expected = peer.rx_next_reliable_seq;
                    peer.assemblies
                        .retain(|&s, a| s >= next_expected || now - a.created_at < 10.0);
                    res
                };
                if let Some(item) = completed {
                    peer.rx_reorder.insert(frame.seq, item);
                    while let Some((sid, payload)) =
                        peer.rx_reorder.remove(&peer.rx_next_reliable_seq)
                    {
                        peer.rx_next_reliable_seq =
                            peer.rx_next_reliable_seq.wrapping_add(1).max(1);
                        events.push(NetEvent::ReliableMessage {
                            from: pid,
                            session_id: sid,
                            payload,
                        });
                    }
                    if peer.rx_reorder.len() > 512 {
                        self.addr_to_peer.remove(&sender);
                        self.peers_by_id.remove(&pid);
                        if self.role == NetRole::Client && pid == PeerId::HOST {
                            self.client_connected = false;
                            self.host_addr = None;
                        }
                        events.push(NetEvent::PeerDisconnected {
                            peer: pid,
                            reason: "reliable buffer overflow".to_string(),
                        });
                    }
                }
            }
            Channel::LanProbe => {
                // Direct unicast discovery probe (e.g. from a Tailscale peer browser).
                if self.role == NetRole::Host
                    && let Some((ref name, ref mode, count, in_game)) = self.beacon_meta
                {
                    let ann = RoomAnnouncement {
                        host_addr: self.local_addr,
                        game_port: self.local_addr.port(),
                        room_name: name.clone(),
                        mode_tag: mode.clone(),
                        player_count: count,
                        max_players: MAX_LOCAL_PLAYERS as u8,
                        in_game,
                        last_seen: now,
                    };
                    let reply = PacketFrame {
                        channel: Channel::LanBeacon,
                        session_id: self.session_id,
                        ignore_session: true,
                        seq: 0,
                        chunk_idx: 0,
                        chunk_total: 1,
                        payload: ann.encode_beacon(),
                    }
                    .encode();
                    self.socket.send_to(&reply, sender);
                }
            }
            Channel::LanBeacon => {
                if self.role == NetRole::Offline
                    && let Some(ann) = RoomAnnouncement::decode_beacon(sender, &frame.payload, now)
                {
                    Self::record_room_announcement(&mut self.lan_rooms, ann);
                }
            }
        }
    }

    fn record_room_announcement(rooms: &mut Vec<RoomAnnouncement>, ann: RoomAnnouncement) {
        let key = ann.connect_addr();
        if let Some(existing) = rooms.iter_mut().find(|r| r.connect_addr() == key) {
            *existing = ann;
        } else {
            rooms.push(ann);
        }
    }
}
