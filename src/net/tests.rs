use std::net::{Ipv4Addr, SocketAddr};
use std::thread;
use std::time::Duration;

use bevy::math::Vec2;

use super::*;

#[test]
fn wire_codec_and_rle_round_trip() {
    let mut w = WireWriter::new();
    w.write_bool(true);
    w.write_u8(42);
    w.write_i16(-1234);
    w.write_u32(0xDEAD_BEEF);
    w.write_vec2(Vec2::new(12.5, -99.25));
    w.write_str("RAMBRO");
    let raw = vec![0u8; 400];
    let mut mixed = raw;
    mixed.extend_from_slice(&[7, 7, 7, 3, 9, 9]);
    let rle = rle_encode(&mixed);
    assert!(rle.len() < 20);
    w.write_bytes(&rle);

    let bytes = w.into_bytes();
    let mut r = WireReader::new(&bytes);
    assert_eq!(r.read_bool(), Some(true));
    assert_eq!(r.read_u8(), Some(42));
    assert_eq!(r.read_i16(), Some(-1234));
    assert_eq!(r.read_u32(), Some(0xDEAD_BEEF));
    assert_eq!(r.read_vec2(), Some(Vec2::new(12.5, -99.25)));
    assert_eq!(r.read_str().as_deref(), Some("RAMBRO"));
    let got_rle = r.read_bytes().unwrap();
    assert_eq!(rle_decode(&got_rle, 1024).unwrap(), mixed);
}

#[test]
fn interp_buffer_interpolates_smoothly_and_prunes_elapsed_states() {
    let mut buf = InterpBuffer::new(0.10);
    buf.push(1.0, Vec2::new(0.0, 0.0));
    buf.push(1.1, Vec2::new(100.0, 50.0));
    buf.push(1.2, Vec2::new(200.0, 100.0));

    // At now=1.15, target = 1.05 -> midpoint between (1.0, 0) and (1.1, 100,50).
    let p = buf.sample(1.15).unwrap();
    assert!((p.x - 50.0).abs() < 0.01 && (p.y - 25.0).abs() < 0.01);

    // At now=1.25, target = 1.15 -> prunes 1.0, interpolates between 1.1 and 1.2.
    let p2 = buf.sample(1.25).unwrap();
    assert!((p2.x - 150.0).abs() < 0.01 && (p2.y - 75.0).abs() < 0.01);
    assert_eq!(buf.len(), 2);
}

#[test]
fn udp_host_and_client_handshake_chunked_reliable_and_session_filter() {
    let mut host = UdpNetPeer::host(0, "TEST ROOM", "P1_HOST").expect("bind host");
    let host_addr = host.local_addr();
    let connect_addr = std::net::SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        host_addr.port(),
    );
    let mut client = UdpNetPeer::connect(connect_addr, "P2_JOINER").expect("bind client");

    let mut now = 1.0;
    let mut host_saw_peer = None;
    let mut client_assigned = None;
    for _ in 0..40 {
        for ev in client.poll(now) {
            if let NetEvent::ConnectedToHost { assigned_peer, .. } = ev {
                client_assigned = Some(assigned_peer);
            }
        }
        for ev in host.poll(now) {
            if let NetEvent::PeerConnected { peer, name } = ev {
                assert_eq!(name, "P2_JOINER");
                host_saw_peer = Some(peer);
            }
        }
        if host_saw_peer.is_some() && client_assigned.is_some() {
            break;
        }
        now += 0.05;
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(host_saw_peer, Some(PeerId(1)));
    assert_eq!(client_assigned, Some(PeerId(1)));

    // Send a 5 KB payload (forces 5 MTU chunks) reliably from Host -> Client.
    let big_payload: Vec<u8> = (0..5000).map(|i| (i % 251) as u8).collect();
    host.send_reliable(PeerId(1), &big_payload, false, now);

    // Send an unreliable packet from Client -> Host.
    client.send_unreliable(PeerId::HOST, b"INPUT_FRAME_60HZ", false);

    let mut got_big = None;
    let mut got_input = None;
    for _ in 0..40 {
        for ev in client.poll(now) {
            if let NetEvent::ReliableMessage { payload, .. } = ev {
                got_big = Some(payload);
            }
        }
        for ev in host.poll(now) {
            if let NetEvent::UnreliableMessage { payload, .. } = ev {
                got_input = Some(payload);
            }
        }
        if got_big.is_some() && got_input.is_some() {
            break;
        }
        now += 0.02;
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(got_big.as_deref(), Some(big_payload.as_slice()));
    assert_eq!(got_input.as_deref(), Some(b"INPUT_FRAME_60HZ".as_slice()));

    // Bumping Host session_id drops stale unreliable messages from Client's old session.
    host.bump_session_id();
    client.send_unreliable(PeerId::HOST, b"STALE_OLD_LEVEL", false);
    thread::sleep(Duration::from_millis(10));
    let stale_received = host
        .poll(now + 0.1)
        .into_iter()
        .any(|e| matches!(e, NetEvent::UnreliableMessage { .. }));
    assert!(!stale_received, "stale session packet must be dropped");

    // Graceful disconnect notifies Host immediately.
    client.disconnect();
    thread::sleep(Duration::from_millis(10));
    let saw_dc = host
        .poll(now + 0.2)
        .into_iter()
        .any(|e| matches!(e, NetEvent::PeerDisconnected { peer, .. } if peer == PeerId(1)));
    assert!(saw_dc);
}

#[test]
fn lobby_state_and_chat_log_work() {
    let mut lobby = NetLobbyState::default();
    lobby.slots[0].occupied = true;
    lobby.slots[0].name = "RAMBRO".into();
    lobby.slots[1].occupied = true;
    lobby.slots[1].owner = PeerId(1);
    lobby.slots[1].name = "BROMMANDO".into();
    lobby.slots[1].ready = true;
    lobby.slots[1].ping_ms = 24;

    let decoded = NetLobbyState::decode(&lobby.encode()).unwrap();
    assert_eq!(decoded, lobby);
    assert_eq!(decoded.player_count(), 2);
    assert_eq!(decoded.first_free_slot(), Some(2));

    let mut chat = NetChatLog::default();
    chat.push(Some(0), "RAMBRO", "GO GO GO!");
    chat.tick(5.0);
    assert_eq!(chat.entries.len(), 1);
    chat.tick(4.0);
    assert!(chat.entries.is_empty());
}

#[test]
fn input_history_and_reconciliation_work() {
    let mut hist: InputHistory<f32> = InputHistory::new(16);
    let s1 = hist.push(0.016, 1.0);
    let s2 = hist.push(0.016, 1.0);
    let s3 = hist.push(0.016, -1.0);
    assert_eq!((s1, s2, s3), (1, 2, 3));
    assert_eq!(hist.len(), 3);

    hist.ack(2);
    assert_eq!(hist.len(), 1);
    assert_eq!(hist.unacked()[0].seq, 3);
    assert_eq!(hist.unacked()[0].input, -1.0);

    // Small error within deadzone: no new offset.
    let (pos, off) = reconcile_position(
        Vec2::new(100.0, 50.0),
        Vec2::new(100.5, 50.0),
        Vec2::ZERO,
        1.5,
        48.0,
    );
    assert_eq!(pos, Vec2::new(100.5, 50.0));
    assert_eq!(off, Vec2::ZERO);

    // Medium error: smooth offset absorbs the delta without jumping.
    let (pos2, off2) = reconcile_position(
        Vec2::new(110.0, 50.0),
        Vec2::new(100.0, 50.0),
        Vec2::ZERO,
        1.5,
        48.0,
    );
    assert_eq!(pos2, Vec2::new(100.0, 50.0));
    assert_eq!(off2, Vec2::new(10.0, 0.0));
    let decayed = decay_visual_offset(off2, 0.05, 18.0);
    assert!(decayed.x > 0.0 && decayed.x < off2.x);

    // Large error (teleport/respawn): hard snap with zero residual offset.
    let (pos3, off3) = reconcile_position(
        Vec2::new(200.0, 50.0),
        Vec2::new(100.0, 50.0),
        Vec2::new(5.0, 0.0),
        1.5,
        48.0,
    );
    assert_eq!(pos3, Vec2::new(100.0, 50.0));
    assert_eq!(off3, Vec2::ZERO);
}

#[test]
fn tailscale_status_json_room_code_and_resolve_work() {
    let sample = r#"{
        "BackendState": "Running",
        "Self": {
            "HostName": "macbook-pro",
            "DNSName": "macbook-pro.tail1234.ts.net.",
            "TailscaleIPs": ["100.88.12.34", "fd7a:115c:a1e0::1"],
            "Relay": "fra"
        },
        "Peer": {
            "node-a": {
                "HostName": "friend-pc",
                "DNSName": "friend-pc.tail1234.ts.net.",
                "TailscaleIPs": ["100.99.45.67"],
                "Online": true,
                "Active": true,
                "Relay": "ams"
            },
            "node-b": {
                "HostName": "offline-box",
                "DNSName": "offline-box.tail1234.ts.net.",
                "TailscaleIPs": ["100.100.1.2"],
                "Online": false,
                "Active": false,
                "Relay": ""
            }
        }
    }"#;
    let info = TailscaleInfo::parse_status_json(sample).expect("parse status json");
    assert!(info.running);
    assert_eq!(info.self_ip, Some(Ipv4Addr::new(100, 88, 12, 34)));
    assert_eq!(info.self_dns, "macbook-pro.tail1234.ts.net");
    assert_eq!(info.online_peer_count(), 1);

    let probes = info.online_probe_addrs(DEFAULT_GAME_PORT);
    assert_eq!(probes.len(), 2);
    assert!(probes.contains(&SocketAddr::from(([100, 99, 45, 67], DEFAULT_GAME_PORT))));
    assert!(probes.contains(&SocketAddr::from(([100, 88, 12, 34], DEFAULT_GAME_PORT))));

    assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
    assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
    assert!(!is_tailscale_ipv4(Ipv4Addr::new(192, 168, 1, 10)));
    assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 128, 0, 1)));

    // Room code round-trip for default port (8 chars XXXX-XXXX) and custom port (12 chars).
    let ip = Ipv4Addr::new(100, 88, 12, 34);
    let short_code = encode_room_code(ip, DEFAULT_GAME_PORT, DEFAULT_GAME_PORT);
    assert_eq!(short_code.len(), 9);
    assert_eq!(
        decode_room_code(&short_code.to_lowercase(), DEFAULT_GAME_PORT),
        Some(SocketAddr::from((ip, DEFAULT_GAME_PORT)))
    );
    let custom_code = encode_room_code(ip, 9999, DEFAULT_GAME_PORT);
    assert_eq!(custom_code.len(), 14);
    assert_eq!(
        decode_room_code(&custom_code, DEFAULT_GAME_PORT),
        Some(SocketAddr::from((ip, 9999)))
    );

    // Mutating a character must trip the CRC-8 checksum.
    let mut bad: Vec<u8> = short_code.bytes().collect();
    bad[0] = if bad[0] == b'0' { b'1' } else { b'0' };
    let bad_str = String::from_utf8(bad).unwrap();
    assert_eq!(decode_room_code(&bad_str, DEFAULT_GAME_PORT), None);
    assert!(resolve_connect_addr(&bad_str, DEFAULT_GAME_PORT).is_err());

    // Resolver accepts room codes, bare IPs, IP:port, and localhost DNS.
    assert_eq!(
        resolve_connect_addr(&short_code, DEFAULT_GAME_PORT).unwrap(),
        SocketAddr::from((ip, DEFAULT_GAME_PORT))
    );
    assert_eq!(
        resolve_connect_addr("100.99.45.67", DEFAULT_GAME_PORT).unwrap(),
        SocketAddr::from(([100, 99, 45, 67], DEFAULT_GAME_PORT))
    );
    assert_eq!(
        resolve_connect_addr("localhost:7788", DEFAULT_GAME_PORT).unwrap(),
        SocketAddr::from(([127, 0, 0, 1], 7788))
    );
}

#[test]
fn unicast_lan_probe_discovers_host_over_non_broadcast_transport() {
    let mut host = UdpNetPeer::host(0, "TAILSCALE ROOM", "HOST").unwrap();
    let host_port = host.local_addr().port();
    host.update_lan_beacon("TAILSCALE ROOM", "CAMPAIGN", 2, false);

    // Browser binds an unrelated discovery port so LAN broadcast cannot reach it;
    // discovery MUST happen solely via unicast `Channel::LanProbe` -> `Channel::LanBeacon`.
    let mut browser = UdpNetPeer::lan_browser(0).unwrap();
    browser.set_probe_targets(vec![SocketAddr::from(([127, 0, 0, 1], host_port))]);

    let mut now = 0.0;
    let mut found = false;
    for _ in 0..20 {
        now += 0.1;
        let _ = browser.poll(now);
        let _ = host.poll(now);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let _ = browser.poll(now);
        if browser
            .lan_rooms()
            .iter()
            .any(|r| r.room_name == "TAILSCALE ROOM" && r.game_port == host_port)
        {
            found = true;
            break;
        }
    }
    assert!(
        found,
        "Unicast LanProbe should discover Host over non-broadcast transport"
    );
}

#[test]
fn ws_rfc6455_accept_and_url_parser_work() {
    // Official RFC 6455 Section 1.3 handshake test vector.
    assert_eq!(
        ws_bridge::compute_ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert!(is_ws_url("wss://mac.tail123.ts.net/broforce"));
    assert!(is_ws_url("https://mac.tail123.ts.net/broforce"));
    assert!(is_ws_url("ws://127.0.0.1:7778"));
    assert!(!is_ws_url("100.88.12.34:7777"));

    let u1 = parse_ws_url("wss://mac.tail123.ts.net/broforce").unwrap();
    assert!(u1.tls);
    assert_eq!(u1.host, "mac.tail123.ts.net");
    assert_eq!(u1.port, 443);
    assert_eq!(u1.path, "/broforce");

    let u2 = parse_ws_url("https://mac.tail123.ts.net").unwrap();
    assert!(u2.tls);
    assert_eq!(u2.port, 443);
    assert_eq!(u2.path, "/");

    let u3 = parse_ws_url("ws://127.0.0.1:7778/ws").unwrap();
    assert!(!u3.tls);
    assert_eq!(u3.host, "127.0.0.1");
    assert_eq!(u3.port, 7778);
    assert_eq!(u3.path, "/ws");
}

#[test]
fn ws_bridge_connects_udp_client_to_udp_host_with_reliable_and_unreliable() {
    let mut host = UdpNetPeer::host(0, "FUNNEL ROOM", "HOST").unwrap();
    let host_udp = SocketAddr::from(([127, 0, 0, 1], host.local_addr().port()));

    let host_bridge = WsHostBridge::start(0, host_udp).expect("start ws host bridge");
    let ws_url = format!(
        "ws://127.0.0.1:{}/broforce",
        host_bridge.local_addr().port()
    );
    let client_bridge = WsClientBridge::connect(&ws_url).expect("start ws client bridge");

    let mut client = UdpNetPeer::connect(client_bridge.local_addr(), "FRIEND").unwrap();

    // 1. Handshake through WS bridge (Client UDP -> WsClientBridge -> WS -> WsHostBridge -> Host UDP).
    let mut now = 0.0;
    let mut host_peer = None;
    for _ in 0..80 {
        now += 0.05;
        let _ = client.poll(now);
        for ev in host.poll(now) {
            if let NetEvent::PeerConnected { peer, .. } = ev {
                host_peer = Some(peer);
            }
        }
        thread::sleep(Duration::from_millis(5));
        let _ = client.poll(now);
        if client.is_connected() && host_peer.is_some() {
            break;
        }
    }
    assert!(
        client_bridge.is_connected(),
        "WS bridge should be connected, err={:?}",
        client_bridge.last_error()
    );
    assert!(
        client.is_connected(),
        "UdpNetPeer client must handshake through WS bridge"
    );
    let remote = host_peer.expect("Host must see connected WS client");

    // 2. Multi-chunk reliable message (3000 bytes) Host -> Client + unreliable Client -> Host.
    let big_payload: Vec<u8> = (0..3000).map(|i| (i % 251) as u8).collect();
    host.send_reliable(remote, &big_payload, false, now);
    client.send_unreliable(PeerId::HOST, b"PING_OVER_WS", false);

    let mut got_big = false;
    let mut got_small = false;
    for _ in 0..80 {
        now += 0.05;
        for ev in host.poll(now) {
            if let NetEvent::UnreliableMessage { payload, .. } = ev
                && payload == b"PING_OVER_WS"
            {
                got_small = true;
            }
        }
        for ev in client.poll(now) {
            if let NetEvent::ReliableMessage { payload, .. } = ev
                && payload == big_payload
            {
                got_big = true;
            }
        }
        if got_big && got_small {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        got_big,
        "Multi-chunk reliable payload must arrive intact over WS bridge"
    );
    assert!(
        got_small,
        "Unreliable payload must arrive intact over WS bridge"
    );
}

#[test]
fn udp_relay_server_creates_joins_and_forwards_packets() {
    use std::net::UdpSocket;

    let mut relay = UdpRelayServer::bind(0).unwrap();
    let relay_addr = SocketAddr::from(([127, 0, 0, 1], relay.local_addr().port()));

    let host_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    host_sock
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let client_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    client_sock
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();

    // Host creates room and receives 4-char code.
    host_sock
        .send_to(&relay_create_packet(), relay_addr)
        .unwrap();
    thread::sleep(Duration::from_millis(5));
    relay.poll(1.0);
    let mut buf = [0u8; 64];
    let (n, _) = host_sock.recv_from(&mut buf).unwrap();
    let code = parse_relay_code_reply(&buf[..n]).expect("host room code");
    assert_eq!(relay.room_count(), 1);

    // Client joins using code.
    client_sock
        .send_to(&relay_join_packet(code), relay_addr)
        .unwrap();
    thread::sleep(Duration::from_millis(5));
    relay.poll(1.1);
    let (n2, _) = client_sock.recv_from(&mut buf).unwrap();
    assert_eq!(parse_relay_code_reply(&buf[..n2]), Some(code));

    // Client sends opaque game datagram -> forwarded to Host!
    client_sock
        .send_to(&relay_data_packet(b"BROFORCE_RELAY"), relay_addr)
        .unwrap();
    thread::sleep(Duration::from_millis(5));
    relay.poll(1.2);
    let (n3, _) = host_sock.recv_from(&mut buf).unwrap();
    assert_eq!(&buf[..n3], b"BROFORCE_RELAY");
}

#[test]
fn reliable_session_transition_delivers_fifo_without_ack_and_drop() {
    let mut host = UdpNetPeer::host(0, "FIFO ROOM", "HOST").unwrap();
    let connect_addr = SocketAddr::from(([127, 0, 0, 1], host.local_addr().port()));
    let mut client = UdpNetPeer::connect(connect_addr, "CLIENT").unwrap();

    let mut now = 1.0;
    for _ in 0..40 {
        let _ = client.poll(now);
        let _ = host.poll(now);
        if client.is_connected() && !host.connected_peers().is_empty() {
            break;
        }
        now += 0.05;
        thread::sleep(Duration::from_millis(3));
    }
    assert!(client.is_connected());

    // Host bumps session_id and immediately sends SceneStart + TerrainFullRle + TerrainDelta
    // before Client has had any chance to call `set_session_id`.
    let new_sid = host.bump_session_id();
    host.send_reliable(PeerId(1), b"SCENE_START", true, now);
    host.send_reliable(PeerId(1), b"TERRAIN_FULL", false, now);
    host.send_reliable(PeerId(1), b"TERRAIN_DELTA_1", false, now);
    host.send_reliable(PeerId(1), b"TERRAIN_DELTA_2", false, now);

    // Oversized unreliable payload must be dropped safely rather than truncated.
    host.send_unreliable(PeerId(1), &vec![0xAA; MAX_CHUNK_PAYLOAD + 128], true);

    thread::sleep(Duration::from_millis(15));
    let mut received: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut saw_unreliable = false;
    for _ in 0..20 {
        for ev in client.poll(now) {
            match ev {
                NetEvent::ReliableMessage {
                    session_id,
                    payload,
                    ..
                } => received.push((session_id, payload)),
                NetEvent::UnreliableMessage { .. } => saw_unreliable = true,
                _ => {}
            }
        }
        if received.len() == 4 {
            break;
        }
        now += 0.02;
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !saw_unreliable,
        "oversized unreliable datagram must be dropped"
    );
    assert_eq!(
        received,
        vec![
            (new_sid, b"SCENE_START".to_vec()),
            (new_sid, b"TERRAIN_FULL".to_vec()),
            (new_sid, b"TERRAIN_DELTA_1".to_vec()),
            (new_sid, b"TERRAIN_DELTA_2".to_vec()),
        ]
    );
}

#[test]
fn client_handshake_times_out_and_full_room_rejects() {
    // 1. Timeout against an unreachable local port (no host bound).
    let unused = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let dead_addr = unused.local_addr().unwrap();
    drop(unused);
    let mut lonely = UdpNetPeer::connect(dead_addr, "LONELY").unwrap();
    let _ = lonely.poll(1.0);
    let events = lonely.poll(10.0);
    assert!(
        events.iter().any(
            |e| matches!(e, NetEvent::PeerDisconnected { peer, reason } if *peer == PeerId::HOST && reason.contains("timed out"))
        ),
        "handshake must time out cleanly, got: {events:?}"
    );

    // 2. Full room (3 remote clients fill slots 1..=3; 4th remote client gets ROOM FULL).
    let mut host = UdpNetPeer::host(0, "FULL ROOM", "HOST").unwrap();
    let host_addr = SocketAddr::from(([127, 0, 0, 1], host.local_addr().port()));
    let mut clients: Vec<UdpNetPeer> = (0..3)
        .map(|i| UdpNetPeer::connect(host_addr, format!("P{}", i + 2)).unwrap())
        .collect();
    let mut now = 1.0;
    for _ in 0..40 {
        for c in &mut clients {
            let _ = c.poll(now);
        }
        let _ = host.poll(now);
        if clients.iter().all(|c| c.is_connected()) {
            break;
        }
        now += 0.05;
        thread::sleep(Duration::from_millis(3));
    }
    assert!(clients.iter().all(|c| c.is_connected()));

    let mut extra = UdpNetPeer::connect(host_addr, "EXTRA").unwrap();
    let mut rejected = None;
    for _ in 0..30 {
        for ev in extra.poll(now) {
            if let NetEvent::PeerDisconnected { reason, .. } = ev {
                rejected = Some(reason);
            }
        }
        let _ = host.poll(now);
        if rejected.is_some() {
            break;
        }
        now += 0.05;
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(rejected.as_deref(), Some("ROOM FULL"));
}

#[test]
fn ws_fragmented_message_preserves_payload_across_interleaved_ping() {
    use std::io::Cursor;

    // Frame 1: BINARY, FIN=0, payload "HELLO "
    let mut stream = Vec::new();
    stream.push(0x02); // FIN=0, OP_BINARY
    stream.push(6);
    stream.extend_from_slice(b"HELLO ");
    // Frame 2: PING, FIN=1, payload "hi"
    stream.push(0x89); // FIN=1, OP_PING
    stream.push(2);
    stream.extend_from_slice(b"hi");
    // Frame 3: CONTINUATION, FIN=1, payload "BRO"
    stream.push(0x80); // FIN=1, OP_CONTINUATION
    stream.push(3);
    stream.extend_from_slice(b"BRO");

    let mut cursor = Cursor::new(stream);
    let mut frag = ws_bridge::WsFragState::default();
    let f1 = ws_bridge::read_ws_frame(&mut cursor, &mut frag)
        .unwrap()
        .unwrap();
    assert_eq!(f1.opcode, 0x9); // Interleaved PING returned immediately.
    assert_eq!(f1.payload, b"hi");

    let f2 = ws_bridge::read_ws_frame(&mut cursor, &mut frag)
        .unwrap()
        .unwrap();
    assert_eq!(f2.opcode, 0x2); // Reassembled BINARY message intact!
    assert_eq!(f2.payload, b"HELLO BRO");
}

#[test]
fn parsed_ws_url_normalizes_scheme_host_and_preserves_path_case() {
    let a = parse_ws_url("HTTPS://MyMac.Tail1234.TS.NET/broforce").unwrap();
    assert_eq!(a.to_ws_url(), "wss://mymac.tail1234.ts.net/broforce");

    let b = parse_ws_url("http://127.0.0.1:7778/BroForce").unwrap();
    assert_eq!(b.to_ws_url(), "ws://127.0.0.1:7778/BroForce");

    let c = parse_ws_url("wss://example.ts.net:443/broforce").unwrap();
    assert_eq!(c.to_ws_url(), "wss://example.ts.net/broforce");
}

#[test]
fn cloud_room_code_generate_validate_and_url_builder() {
    for seed in 0..64u64 {
        let code = generate_cloud_room_code(seed.wrapping_mul(0x517C_C1B7_2722_0A95));
        assert_eq!(code.len(), CLOUD_CODE_LEN);
        assert!(is_cloud_room_code(&code), "generated invalid code: {code}");
        assert!(!code.contains(['0', 'O', '1', 'I']));
    }
    assert_eq!(normalize_cloud_room_code(" k7q2 "), Some("K7Q2".into()));
    assert!(!is_cloud_room_code("K7Q2-ABCD"));
    assert!(!is_cloud_room_code("O01I"));
    assert!(!is_cloud_room_code("127.0.0.1"));

    let host_url = build_cloud_relay_url("https://example.workers.dev/play/relay/", "k7q2", true)
        .expect("build host url");
    assert_eq!(
        host_url,
        "wss://example.workers.dev/play/relay/K7Q2?role=host"
    );
    let client_url = build_cloud_relay_url("http://127.0.0.1:8787/relay", "K7Q2", false).unwrap();
    assert_eq!(client_url, "ws://127.0.0.1:8787/relay/K7Q2?role=client");
}

#[test]
fn relay_batch_encode_decode_handles_multi_records_and_truncated_input() {
    let encoded = encode_relay_batch(&[(1, b"HELLO"), (RELAY_BROADCAST_SLOT, b"WORLD!")]);
    let decoded = decode_relay_batch(&encoded);
    assert_eq!(
        decoded,
        vec![
            (1u8, b"HELLO".to_vec()),
            (RELAY_BROADCAST_SLOT, b"WORLD!".to_vec()),
        ]
    );
    // Truncated trailing record is safely ignored without panicking.
    let mut bad = encoded.clone();
    bad.extend_from_slice(&[2, 50, 0, 1, 2]);
    assert_eq!(decode_relay_batch(&bad), decoded);
}

#[test]
fn cloud_relay_host_and_client_roundtrip_over_ws_relay() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock relay");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    // Minimal 2-peer RFC 6455 relay mirroring Cloudflare `RelayRoom` DO semantics.
    let server = thread::spawn(move || {
        fn accept_ws(mut stream: std::net::TcpStream) -> (std::net::TcpStream, bool) {
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") && buf.len() < 4096 {
                stream.read_exact(&mut b).unwrap();
                buf.push(b[0]);
            }
            let req = String::from_utf8_lossy(&buf).into_owned();
            let is_host = req.contains("role=host");
            assert!(
                req.contains("Authorization: Bearer TEST_SECRET"),
                "missing bearer token in upgrade: {req}"
            );
            let key = req
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let accept = ws_bridge::compute_ws_accept(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_millis(5)));
            (stream, is_host)
        }

        let (s1, h1) = accept_ws(listener.accept().unwrap().0);
        let (s2, h2) = accept_ws(listener.accept().unwrap().0);
        assert_ne!(h1, h2);
        let (host_s, client_s) = if h1 { (s1, s2) } else { (s2, s1) };
        let host_w = Arc::new(Mutex::new(host_s.try_clone().unwrap()));
        let client_w = Arc::new(Mutex::new(client_s.try_clone().unwrap()));

        let stop_a = Arc::clone(&stop_srv);
        let client_w_a = Arc::clone(&client_w);
        let t_h2c = thread::spawn(move || {
            let mut r = host_s;
            let mut frag = ws_bridge::WsFragState::default();
            while !stop_a.load(Ordering::Relaxed) {
                if let Ok(Some(f)) = ws_bridge::read_ws_frame(&mut r, &mut frag)
                    && f.opcode == ws_bridge::OP_BINARY
                {
                    let recs = decode_relay_batch(&f.payload);
                    let fwd: Vec<(u8, &[u8])> = recs
                        .iter()
                        .filter(|(s, _)| *s == 1 || *s == RELAY_BROADCAST_SLOT)
                        .map(|(_, p)| (0u8, p.as_slice()))
                        .collect();
                    if !fwd.is_empty() {
                        let out = encode_relay_batch(&fwd);
                        let _ = ws_bridge::write_ws_frame(
                            &mut *client_w_a.lock().unwrap(),
                            ws_bridge::OP_BINARY,
                            &out,
                            false,
                        );
                    }
                }
            }
        });

        let mut r = client_s;
        let mut frag = ws_bridge::WsFragState::default();
        while !stop_srv.load(Ordering::Relaxed) {
            if let Ok(Some(f)) = ws_bridge::read_ws_frame(&mut r, &mut frag)
                && f.opcode == ws_bridge::OP_BINARY
            {
                let recs = decode_relay_batch(&f.payload);
                let fwd: Vec<(u8, &[u8])> = recs.iter().map(|(_, p)| (1u8, p.as_slice())).collect();
                if !fwd.is_empty() {
                    let out = encode_relay_batch(&fwd);
                    let _ = ws_bridge::write_ws_frame(
                        &mut *host_w.lock().unwrap(),
                        ws_bridge::OP_BINARY,
                        &out,
                        false,
                    );
                }
            }
        }
        let _ = t_h2c.join();
    });

    let base = format!("ws://127.0.0.1:{port}/play/relay");
    let host_url = build_cloud_relay_url(&base, "K7Q2", true).unwrap();
    let client_url = build_cloud_relay_url(&base, "K7Q2", false).unwrap();

    let mut host =
        UdpNetPeer::host_cloud_relay(&host_url, Some("TEST_SECRET"), "CLOUD", "HOSTBRO").unwrap();
    let mut client =
        UdpNetPeer::connect_cloud_relay(&client_url, Some("TEST_SECRET"), "CLIBRO").unwrap();

    let mut now = 0.0;
    let mut remote_peer = None;
    for _ in 0..100 {
        now += 0.05;
        for ev in host.poll(now) {
            if let NetEvent::PeerConnected { peer, name } = ev {
                assert_eq!(name, "CLIBRO");
                remote_peer = Some(peer);
            }
        }
        let _ = client.poll(now);
        if client.is_connected() && remote_peer.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let remote = remote_peer.expect("Host must accept cloud relay client");
    assert!(
        client.is_connected(),
        "Client must handshake via cloud relay"
    );

    // Test batched Host broadcast unreliable + multi-chunk reliable (3000 B) + Client input.
    let big: Vec<u8> = (0..3000).map(|i| (i % 241) as u8).collect();
    host.broadcast_unreliable(b"WORLD_TICK_60HZ", false);
    host.send_reliable(remote, &big, false, now);
    host.flush();
    client.send_unreliable(PeerId::HOST, b"CLIENT_INPUT", false);
    client.flush();

    let (mut got_bcast, mut got_big, mut got_input) = (false, false, false);
    for _ in 0..100 {
        now += 0.05;
        for ev in host.poll(now) {
            if let NetEvent::UnreliableMessage { payload, .. } = ev
                && payload == b"CLIENT_INPUT"
            {
                got_input = true;
            }
        }
        for ev in client.poll(now) {
            match ev {
                NetEvent::UnreliableMessage { payload, .. } if payload == b"WORLD_TICK_60HZ" => {
                    got_bcast = true;
                }
                NetEvent::ReliableMessage { payload, .. } if payload == big => {
                    got_big = true;
                }
                _ => {}
            }
        }
        if got_bcast && got_big && got_input {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        got_bcast,
        "Host broadcast unreliable must reach cloud client"
    );
    assert!(got_big, "Host multi-chunk reliable must reach cloud client");
    assert!(got_input, "Client unreliable input must reach cloud host");

    stop.store(true, Ordering::Relaxed);
    host.disconnect();
    client.disconnect();
    let _ = server.join();
}
