//! Optional standalone UDP Room-Code Relay server (`MatchMaking.cs` / `FuckNet.cs`).
//!
//! For deployments on a public VPS where raw UDP is preferred over Tailscale
//! Funnel WebSockets, [`UdpRelayServer`] binds a single UDP port, allocates
//! 4-character Crockford Base32 room codes, and forwards opaque game datagrams
//! between the Host and up to 3 Clients without requiring port forwarding.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

const MAGIC: [u8; 4] = *b"PFRL";
const OP_CREATE: u8 = 1;
const OP_CREATED: u8 = 2;
const OP_JOIN: u8 = 3;
const OP_JOINED: u8 = 4;
const OP_ERROR: u8 = 5;
const OP_DATA: u8 = 6;

const CODE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const ROOM_TTL_SECS: f64 = 120.0;

#[derive(Debug, Clone)]
struct RelayRoom {
    host: SocketAddr,
    clients: Vec<SocketAddr>,
    last_active: f64,
}

/// Non-blocking UDP Room-Code relay server (`MatchMaking.RELAY_PORT` equivalent).
pub struct UdpRelayServer {
    socket: UdpSocket,
    local_addr: SocketAddr,
    rooms: HashMap<[u8; 4], RelayRoom>,
    peer_to_room: HashMap<SocketAddr, [u8; 4]>,
    rng: u64,
}

impl UdpRelayServer {
    /// Binds the relay server on `0.0.0.0:<port>` (pass `0` for an ephemeral port).
    pub fn bind(port: u16) -> io::Result<Self> {
        let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port))?;
        socket.set_nonblocking(true)?;
        let local_addr = socket.local_addr()?;
        Ok(Self {
            socket,
            local_addr,
            rooms: HashMap::new(),
            peer_to_room: HashMap::new(),
            rng: 0xB40F_04CE_1234_5678,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    fn alloc_code(&mut self) -> [u8; 4] {
        for _ in 0..64 {
            let mut code = [0u8; 4];
            for b in &mut code {
                self.rng = self
                    .rng
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                *b = CODE_ALPHABET[((self.rng >> 59) as usize) & 31];
            }
            if !self.rooms.contains_key(&code) {
                return code;
            }
        }
        *b"BRO0"
    }

    /// Processes all queued UDP packets and expires idle rooms.
    pub fn poll(&mut self, now: f64) {
        let mut buf = [0u8; 2048];
        loop {
            let (len, sender) = match self.socket.recv_from(&mut buf) {
                Ok(pair) => pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            };
            if len < 5 || buf[..4] != MAGIC {
                continue;
            }
            match buf[4] {
                OP_CREATE => {
                    let code = self.alloc_code();
                    self.rooms.insert(
                        code,
                        RelayRoom {
                            host: sender,
                            clients: Vec::new(),
                            last_active: now,
                        },
                    );
                    self.peer_to_room.insert(sender, code);
                    let mut reply = [0u8; 9];
                    reply[..4].copy_from_slice(&MAGIC);
                    reply[4] = OP_CREATED;
                    reply[5..9].copy_from_slice(&code);
                    let _ = self.socket.send_to(&reply, sender);
                }
                OP_JOIN if len >= 9 => {
                    let mut code = [0u8; 4];
                    code.copy_from_slice(&buf[5..9]);
                    if let Some(room) = self.rooms.get_mut(&code) {
                        if !room.clients.contains(&sender) && room.clients.len() < 3 {
                            room.clients.push(sender);
                        }
                        room.last_active = now;
                        self.peer_to_room.insert(sender, code);
                        let mut reply = [0u8; 9];
                        reply[..4].copy_from_slice(&MAGIC);
                        reply[4] = OP_JOINED;
                        reply[5..9].copy_from_slice(&code);
                        let _ = self.socket.send_to(&reply, sender);
                    } else {
                        let mut reply = [0u8; 5];
                        reply[..4].copy_from_slice(&MAGIC);
                        reply[4] = OP_ERROR;
                        let _ = self.socket.send_to(&reply, sender);
                    }
                }
                OP_DATA if len >= 6 => {
                    let Some(&code) = self.peer_to_room.get(&sender) else {
                        continue;
                    };
                    let Some(room) = self.rooms.get_mut(&code) else {
                        continue;
                    };
                    room.last_active = now;
                    let payload = &buf[5..len];
                    if sender == room.host {
                        // Host -> broadcast or send to all joined clients.
                        for &c in &room.clients {
                            let _ = self.socket.send_to(payload, c);
                        }
                    } else {
                        let _ = self.socket.send_to(payload, room.host);
                    }
                }
                _ => {}
            }
        }

        // Expire idle rooms.
        let mut dead = Vec::new();
        for (&code, room) in &self.rooms {
            if now - room.last_active > ROOM_TTL_SECS {
                dead.push(code);
            }
        }
        for code in dead {
            if let Some(room) = self.rooms.remove(&code) {
                self.peer_to_room.remove(&room.host);
                for c in room.clients {
                    self.peer_to_room.remove(&c);
                }
            }
        }
    }
}

/// Encodes a `CREATE` request packet for [`UdpRelayServer`].
pub fn relay_create_packet() -> [u8; 5] {
    [MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], OP_CREATE]
}

/// Encodes a `JOIN` request packet for [`UdpRelayServer`].
pub fn relay_join_packet(code: [u8; 4]) -> [u8; 9] {
    [
        MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], OP_JOIN, code[0], code[1], code[2], code[3],
    ]
}

/// Encodes a `DATA` envelope forwarded by [`UdpRelayServer`].
pub fn relay_data_packet(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.extend_from_slice(&MAGIC);
    out.push(OP_DATA);
    out.extend_from_slice(payload);
    out
}

/// Decodes a `CREATED` / `JOINED` 4-byte room code response from [`UdpRelayServer`].
pub fn parse_relay_code_reply(bytes: &[u8]) -> Option<[u8; 4]> {
    if bytes.len() >= 9 && bytes[..4] == MAGIC && (bytes[4] == OP_CREATED || bytes[4] == OP_JOINED)
    {
        Some([bytes[5], bytes[6], bytes[7], bytes[8]])
    } else {
        None
    }
}
