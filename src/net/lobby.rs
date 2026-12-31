//! Network lobby slots, LAN room advertisements, and fading in-game chat log.

use std::net::SocketAddr;

use bevy::prelude::*;

use crate::input::MAX_LOCAL_PLAYERS;

use super::wire::{WireReader, WireWriter};

/// High-level network role of the running instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetRole {
    #[default]
    Offline,
    Host,
    Client,
}

/// Unique peer identifier (`0 = Host`, `1..=3 = remote clients`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PeerId(pub u8);

impl PeerId {
    pub const HOST: Self = Self(0);

    pub fn is_host(self) -> bool {
        self.0 == 0
    }
}

/// LAN discovery advertisement broadcast by an active Host (`ConnectionLayer.RoomInfo`).
#[derive(Debug, Clone, PartialEq)]
pub struct RoomAnnouncement {
    pub host_addr: SocketAddr,
    pub game_port: u16,
    pub room_name: String,
    pub mode_tag: String,
    pub player_count: u8,
    pub max_players: u8,
    pub in_game: bool,
    pub last_seen: f64,
}

impl RoomAnnouncement {
    pub fn connect_addr(&self) -> SocketAddr {
        SocketAddr::new(self.host_addr.ip(), self.game_port)
    }

    pub fn encode_beacon(&self) -> Vec<u8> {
        let mut w = WireWriter::with_capacity(64);
        w.write_u16(self.game_port);
        w.write_str(&self.room_name);
        w.write_str(&self.mode_tag);
        w.write_u8(self.player_count);
        w.write_u8(self.max_players);
        w.write_bool(self.in_game);
        w.into_bytes()
    }

    pub fn decode_beacon(sender: SocketAddr, bytes: &[u8], now: f64) -> Option<Self> {
        let mut r = WireReader::new(bytes);
        let game_port = r.read_u16()?;
        let room_name = r.read_str()?;
        let mode_tag = r.read_str()?;
        let player_count = r.read_u8()?;
        let max_players = r.read_u8()?;
        let in_game = r.read_bool()?;
        Some(Self {
            host_addr: sender,
            game_port,
            room_name,
            mode_tag,
            player_count,
            max_players,
            in_game,
            last_seen: now,
        })
    }
}

/// One player slot in a networked lobby (`0..MAX_LOCAL_PLAYERS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetLobbySlot {
    pub occupied: bool,
    pub owner: PeerId,
    pub name: String,
    pub ready: bool,
    pub ping_ms: u16,
}

impl Default for NetLobbySlot {
    fn default() -> Self {
        Self {
            occupied: false,
            owner: PeerId::HOST,
            name: String::new(),
            ready: false,
            ping_ms: 0,
        }
    }
}

/// Synchronized 4-slot lobby roster shared by Host and Clients.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct NetLobbyState {
    pub room_name: String,
    pub mode_tag: String,
    pub slots: [NetLobbySlot; MAX_LOCAL_PLAYERS],
}

impl Default for NetLobbyState {
    fn default() -> Self {
        Self {
            room_name: "BROFORCE LAN".to_string(),
            mode_tag: "CAMPAIGN".to_string(),
            slots: std::array::from_fn(|_| NetLobbySlot::default()),
        }
    }
}

impl NetLobbyState {
    pub fn player_count(&self) -> usize {
        self.slots.iter().filter(|s| s.occupied).count()
    }

    pub fn first_free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| !s.occupied)
    }

    pub fn slot_for_peer(&self, peer: PeerId) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.occupied && s.owner == peer)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = WireWriter::with_capacity(128);
        w.write_str(&self.room_name);
        w.write_str(&self.mode_tag);
        for slot in &self.slots {
            w.write_bool(slot.occupied);
            w.write_u8(slot.owner.0);
            w.write_str(&slot.name);
            w.write_bool(slot.ready);
            w.write_u16(slot.ping_ms);
        }
        w.into_bytes()
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = WireReader::new(bytes);
        let room_name = r.read_str()?;
        let mode_tag = r.read_str()?;
        let mut slots = std::array::from_fn(|_| NetLobbySlot::default());
        for slot in &mut slots {
            slot.occupied = r.read_bool()?;
            slot.owner = PeerId(r.read_u8()?);
            slot.name = r.read_str()?;
            slot.ready = r.read_bool()?;
            slot.ping_ms = r.read_u16()?;
        }
        Some(Self {
            room_name,
            mode_tag,
            slots,
        })
    }
}

/// One entry in the fading in-game multiplayer chat feed (`ChatSystem` / `NewChatController`).
#[derive(Debug, Clone, PartialEq)]
pub struct NetChatEntry {
    pub sender_slot: Option<u8>,
    pub sender_name: String,
    pub text: String,
    pub ttl: f32,
}

/// Ring buffer of recent multiplayer chat messages + active typing buffer.
#[derive(Resource, Debug, Clone)]
pub struct NetChatLog {
    pub entries: Vec<NetChatEntry>,
    pub max_entries: usize,
    pub default_ttl: f32,
    pub typing: bool,
    pub draft: String,
}

impl Default for NetChatLog {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            max_entries: 8,
            default_ttl: 8.0,
            typing: false,
            draft: String::new(),
        }
    }
}

impl NetChatLog {
    pub fn push(
        &mut self,
        sender_slot: Option<u8>,
        sender_name: impl Into<String>,
        text: impl Into<String>,
    ) {
        self.entries.push(NetChatEntry {
            sender_slot,
            sender_name: sender_name.into(),
            text: text.into(),
            ttl: self.default_ttl,
        });
        if self.entries.len() > self.max_entries {
            let drain = self.entries.len() - self.max_entries;
            self.entries.drain(0..drain);
        }
    }

    pub fn tick(&mut self, dt: f32) {
        for e in &mut self.entries {
            e.ttl = (e.ttl - dt).max(0.0);
        }
        self.entries.retain(|e| e.ttl > 0.0 || self.typing);
    }
}
