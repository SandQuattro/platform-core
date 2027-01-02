//! Reusable LAN & Direct-IP UDP multiplayer primitives for 2D platformers.
//!
//! Models a Broforce-style Listen-Server architecture (`ConnectionLayer`,
//! `RPCBatcher`, `SyncController`, `NetworkObject.RunSync`, `ChatSystem`)
//! without external networking dependencies:
//! - Non-blocking `std::net::UdpSocket` with `Reliable` (ACK + retransmit +
//!   MTU chunking) and `Unreliable` (high-frequency inputs/snapshots) channels.
//! - Byte `session_id` (`SID`) filtering to discard stale packets across level
//!   transitions.
//! - UDP broadcast LAN room discovery (`RoomAnnouncement`) + Direct-IP connect.
//! - Timestamped [`InterpBuffer`] for smooth remote-entity interpolation.
//! - [`NetLobbyState`] (4-slot host/client roster) and fading [`NetChatLog`].

pub mod cloud_relay;
pub mod interp;
pub mod lobby;
pub mod predict;
pub mod relay;
pub mod tailscale;
pub mod transport;
#[cfg(target_arch = "wasm32")]
mod wasm_ws;
pub mod wire;
pub mod ws_bridge;

#[cfg(test)]
mod tests;

pub use cloud_relay::{
    CLOUD_CODE_LEN, RELAY_BROADCAST_SLOT, build_cloud_relay_url, decode_relay_batch,
    encode_relay_batch, generate_cloud_room_code, is_cloud_room_code, normalize_cloud_room_code,
};

pub use interp::{InterpBuffer, NetLerp, PingTracker};
pub use lobby::{
    NetChatEntry, NetChatLog, NetLobbySlot, NetLobbyState, NetRole, PeerId, RoomAnnouncement,
};
pub use predict::{InputHistory, InputRecord, decay_visual_offset, reconcile_position};
pub use relay::{
    UdpRelayServer, parse_relay_code_reply, relay_create_packet, relay_data_packet,
    relay_join_packet,
};
pub use tailscale::{
    TailscaleInfo, TailscalePeer, copy_to_clipboard, decode_room_code, encode_room_code,
    is_tailscale_addr, is_tailscale_ipv4, paste_from_clipboard, push_wasm_paste,
    resolve_connect_addr,
};
pub use transport::{DEFAULT_DISCOVERY_PORT, DEFAULT_GAME_PORT, NetEvent, UdpNetPeer};
pub use wire::{
    Channel, MAX_CHUNK_PAYLOAD, PacketFrame, WireReader, WireWriter, rle_decode, rle_encode,
};
pub use ws_bridge::{
    DEFAULT_WS_BRIDGE_PORT, ParsedWsUrl, WsClientBridge, WsHostBridge, is_ws_url, parse_ws_url,
    start_tailscale_funnel, stop_tailscale_funnel,
};
