use super::*;
#[test]
fn i10_relay_before_offer_is_partitioned_by_client_generation_and_restart() {
    let mut q = IceInbox::default();
    for (c, g, r) in [("a", 1, 1), ("a", 1, 2), ("a", 2, 1), ("b", 1, 1)] {
        for _ in 0..2 {
            q.push(
                c,
                g,
                r,
                RTCIceCandidateInit {
                    candidate: format!("candidate:{c}{g}{r} 1 udp 1 127.0.0.1 1 typ relay"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    for (c, g, r) in [("a", 1, 2), ("b", 1, 1), ("a", 2, 1)] {
        let got = q.take(c, g, r);
        assert_eq!(got.len(), 1);
        assert!(got[0].candidate.contains(&format!("{c}{g}{r} ")));
    }
    assert!(q.pending_candidates.is_empty());
}
#[test]
fn v3_07_credentials_and_direct_candidates_survive_configuration() {
    let owner = RemoteP2pTransport::new(MediaStore::new());
    let urls = [
        "turn:turn.example.test:3478?transport=udp",
        "turns:turn.example.test:5349?transport=tcp",
    ];
    owner.update_ice_servers(serde_json::from_value(serde_json::json!([
        {"urls":["stun:stun.example.test", "stuns:stun.example.test", "turn:missing.example.test"]},
        {"urls":urls, "username":"viewer", "credential":"test-password"},
        {"urls":"stun:single.example.test"},
        {"urls":"https://not-ice.example.test"}
    ])).unwrap());
    let config = owner.configuration();
    assert_eq!(config.ice_transport_policy, RTCIceTransportPolicy::All);
    assert_eq!(config.ice_servers.len(), 3);
    assert_eq!(
        config.ice_servers[0].urls,
        ["stun:stun.example.test", "stuns:stun.example.test"]
    );
    let turn = &config.ice_servers[1];
    assert_eq!(turn.urls, urls);
    assert_eq!(turn.username, "viewer");
    assert_eq!(turn.credential, "test-password");
    assert_eq!(config.ice_servers[2].urls, ["stun:single.example.test"]);
}
#[tokio::test]
async fn pr_sctp_tail_loss_still_waits_for_t3() {
    use tokio::time::{Instant, timeout};
    use webrtc::{
        sctp::{
            association::{Association, Config},
            chunk::chunk_payload_data::PayloadProtocolIdentifier,
            stream::ReliabilityType,
        },
        util::conn::{Conn, conn_pipe::pipe},
    };
    let (left, tx) = pipe();
    let (rx, right) = pipe();
    let config = |net_conn| Config {
        net_conn,
        max_receive_buffer_size: 0,
        max_message_size: 65536,
        local_port: 5000,
        remote_port: 5000,
        name: "memory".into(),
    };
    let (observed, mut packets) = tokio::sync::mpsc::unbounded_channel();
    let bridge = tokio::spawn(async move {
        let (mut a, mut b) = ([0; 4096], [0; 4096]);
        loop {
            tokio::select! {
                Ok(n)=tx.recv(&mut a)=>{
                    if n==0 {break}
                    // Blackhole user DATA, observe FORWARD-TSN without introducing any reliable control stream.
                    if a[12]==0 || a[12]==192 {let _=observed.send((a[12],n,Instant::now()));continue}
                    if rx.send(&a[..n]).await.is_err(){break}
                },
                Ok(n)=rx.recv(&mut b)=>{if n==0 || tx.send(&b[..n]).await.is_err(){break}},
                else=>break,
            }
        }
    });
    let (a, b) = timeout(Duration::from_secs(4), async {
        tokio::join!(
            Association::client(config(Arc::new(left))),
            Association::server(config(Arc::new(right)))
        )
    })
    .await
    .unwrap();
    let (a, _b) = (a.unwrap(), b.unwrap());
    let stream = a
        .open_stream(1, PayloadProtocolIdentifier::Binary)
        .await
        .unwrap();
    stream.set_reliability_params(true, ReliabilityType::Rexmit, 0);
    stream
        .write(&bytes::Bytes::from(vec![1; 1200]))
        .await
        .unwrap();
    let next = || Duration::from_secs(5);
    let (kind, n, first) = timeout(next(), packets.recv()).await.unwrap().unwrap();
    assert_eq!((kind, n), (0, 1228));
    let (kind, _, when) = timeout(next(), packets.recv()).await.unwrap().unwrap();
    eprintln!(
        "PR-SCTP {n} B tail -> chunk {kind} after {:?}",
        when - first
    );
    assert_eq!(kind, 192);
    assert!(when - first >= Duration::from_millis(990));
    bridge.abort();
}

#[test]
fn restart_while_gathering_returns_the_error_for_the_current_attempt() {
    let error = webrtc::Error::Ice(webrtc::ice::Error::ErrRestartWhenGathering);
    assert_eq!(
        negotiation_error(Ok(Err(error.into()))).to_string(),
        "ice_restart_while_gathering"
    );
}

#[tokio::test]
async fn restart_offer_waits_for_gathering_and_reuses_the_peer() {
    use webrtc::api::setting_engine::SettingEngine;
    use webrtc::util::vnet::net::{Net, NetConfig};

    let mut settings = SettingEngine::default();
    settings.set_vnet(Some(Arc::new(Net::new(Some(NetConfig {
        static_ips: vec!["10.0.0.1".into()],
        ..Default::default()
    })))));
    let api = APIBuilder::new().with_setting_engine(settings).build();
    let connection = Arc::new(
        api.new_peer_connection(RTCConfiguration::default())
            .await
            .unwrap(),
    );
    let viewer = api
        .new_peer_connection(RTCConfiguration::default())
        .await
        .unwrap();
    viewer.create_data_channel(CHANNEL, None).await.unwrap();
    let initial = viewer.create_offer(None).await.unwrap();
    let restart_sdp = initial
        .sdp
        .lines()
        .map(|line| {
            if line.starts_with("a=ice-ufrag:") {
                "a=ice-ufrag:restart"
            } else if line.starts_with("a=ice-pwd:") {
                "a=ice-pwd:restartcredential0000000"
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n";
    connection.set_remote_description(initial).await.unwrap();
    let answer = connection.create_answer(None).await.unwrap();
    let owner = RemoteP2pTransport::new(MediaStore::new());
    let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
    owner.set_relay_events(tx);
    let lane = Arc::new(tokio::sync::Mutex::new(ClientPeer {
        active: Some(Peer {
            generation: 1,
            revision: 1,
            connection: connection.clone(),
            answer: answer.sdp.clone(),
        }),
        ..Default::default()
    }));
    owner
        .peers
        .lock()
        .unwrap()
        .insert("viewer".into(), lane.clone());

    connection.set_local_description(answer).await.unwrap();
    assert_eq!(
        connection.ice_gathering_state(),
        RTCIceGatheringState::Gathering
    );
    owner
        .handle_signal(
            "viewer",
            RemoteP2pSignal::Offer {
                sdp: restart_sdp,
                generation: 1,
                revision: 2,
            },
            || panic!("restart stopped playback"),
        )
        .await
        .unwrap();
    let peers = lane.lock().await;
    let active = peers.active.as_ref().unwrap();
    assert!(Arc::ptr_eq(&active.connection, &connection));
    assert_eq!(active.attempt(), (1, 2));
    assert!(
        std::iter::from_fn(|| frames.try_recv().ok())
            .any(|frame| frame.contains(r#""type":"answer""#))
    );
    drop(peers);
    owner.close_all().await;
    viewer.close().await.unwrap();
}

#[tokio::test]
async fn an_old_close_cannot_retire_a_new_generation() {
    let owner = RemoteP2pTransport::new(MediaStore::new());
    let lane = Arc::new(tokio::sync::Mutex::new(ClientPeer::default()));
    lane.lock().await.active = Some(Peer {
        generation: 2,
        revision: 1,
        connection: owner.create_peer("a").await.unwrap(),
        answer: String::new(),
    });
    owner.peers.lock().unwrap().insert("a".into(), lane.clone());
    owner
        .handle_signal(
            "a",
            RemoteP2pSignal::Close {
                generation: 1,
                revision: 9,
                preserve_playback: false,
            },
            || panic!("retired live playback"),
        )
        .await
        .unwrap();
    assert_eq!(lane.lock().await.active.as_ref().unwrap().generation, 2);
    owner
        .handle_signal(
            "a",
            RemoteP2pSignal::Close {
                generation: 2,
                revision: 1,
                preserve_playback: false,
            },
            || {},
        )
        .await
        .unwrap();
    assert!(lane.lock().await.active.is_none());
}

#[tokio::test]
async fn successive_replacements_and_terminal_retirement_close_every_connection() {
    let owner = RemoteP2pTransport::new(MediaStore::new());
    let mut lane = ClientPeer::default();
    let mut previous = None;
    for generation in 1..=5 {
        let connection = owner.create_peer("viewer").await.unwrap();
        let closing = lane.replace_peer(
            "viewer",
            Peer {
                generation,
                revision: 1,
                connection: connection.clone(),
                answer: String::new(),
            },
        );
        if let Some(old) = previous.replace(connection) {
            assert!(
                lane.retire_attempt("viewer", (generation - 1, 1), "terminal")
                    .is_none()
            );
            closing.unwrap().await.unwrap();
            assert_eq!(old.connection_state(), RTCPeerConnectionState::Closed);
        }
    }
    let now = tokio::time::Instant::now();
    let reason = retire_reason(
        &mut None,
        RTCIceConnectionState::Failed,
        RTCPeerConnectionState::Connecting,
        now,
    )
    .unwrap();
    lane.retire_attempt("viewer", (5, 1), reason)
        .unwrap()
        .await
        .unwrap();
    assert!(lane.active.is_none());
    assert_eq!(lane.retired, (5, 1));
    assert_eq!(
        previous.unwrap().connection_state(),
        RTCPeerConnectionState::Closed
    );
}

#[tokio::test]
async fn disconnected_lease_ignores_brief_outages_and_closes_without_signal() {
    let owner = RemoteP2pTransport::new(MediaStore::new());
    let connection = owner.create_peer("viewer").await.unwrap();
    let mut lane = ClientPeer::default();
    lane.replace_peer(
        "viewer",
        Peer {
            generation: 1,
            revision: 2,
            connection: connection.clone(),
            answer: String::new(),
        },
    );
    let mut disconnected = None;
    let now = tokio::time::Instant::now();
    let lost = RTCIceConnectionState::Disconnected;
    let connected = RTCPeerConnectionState::Connected;
    assert!(retire_reason(&mut disconnected, lost, connected, now).is_none());
    let later = now + DISCONNECTED_LEASE;
    assert!(
        retire_reason(
            &mut disconnected,
            RTCIceConnectionState::Connected,
            connected,
            later
        )
        .is_none()
    );
    assert!(retire_reason(&mut disconnected, lost, connected, later).is_none());
    let reason = retire_reason(
        &mut disconnected,
        lost,
        connected,
        later + DISCONNECTED_LEASE,
    )
    .unwrap();
    lane.retire_attempt("viewer", (1, 2), reason)
        .unwrap()
        .await
        .unwrap();
    assert!(lane.active.is_none());
    assert_eq!(
        connection.connection_state(),
        RTCPeerConnectionState::Closed
    );
}

#[tokio::test]
async fn warning_does_not_cancel_inflight_close() {
    let (release, blocked) = tokio::sync::oneshot::channel();
    let (warning, warned) = tokio::sync::oneshot::channel();
    let cleanup = tokio::spawn(await_close(blocked, Duration::from_millis(1), || {
        warning.send(()).unwrap();
    }));
    warned.await.unwrap();
    assert!(!cleanup.is_finished());
    release.send(42).unwrap();
    assert_eq!(cleanup.await.unwrap().unwrap(), 42);
}
