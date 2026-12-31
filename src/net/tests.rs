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
