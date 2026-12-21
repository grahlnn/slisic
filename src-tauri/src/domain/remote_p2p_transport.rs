use super::{
    media_wire::{CHANNEL, PROBE_SDP},
    media_writer,
    remote_media::MediaStore,
};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;
use webrtc::{
    api::APIBuilder,
    ice::url::{SchemeType, Url},
    ice_transport::{
        ice_candidate::RTCIceCandidateInit, ice_connection_state::RTCIceConnectionState,
        ice_gathering_state::RTCIceGatheringState, ice_server::RTCIceServer,
    },
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
};

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RemoteIceServer {
    #[serde(deserialize_with = "ice_urls")]
    urls: Vec<String>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    credential: String,
}
fn ice_urls<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Urls {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Urls::deserialize(deserializer)? {
        Urls::One(url) => vec![url],
        Urls::Many(urls) => urls,
    })
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum RemoteP2pSignal {
    Offer {
        sdp: String,
        generation: u64,
        revision: u64,
    },
    Answer {
        sdp: String,
        generation: u64,
        revision: u64,
    },
    Candidate {
        candidate: RTCIceCandidateInit,
        generation: u64,
        revision: u64,
    },
    Error {
        reason: String,
        generation: u64,
        revision: u64,
    },
    Close {
        #[serde(default)]
        generation: u64,
        #[serde(default)]
        revision: u64,
        #[serde(default, rename = "preservePlayback")]
        preserve_playback: bool,
    },
}
impl RemoteP2pSignal {
    pub(super) fn attempt(&self) -> (u64, u64) {
        match self {
            Self::Offer {
                generation,
                revision,
                ..
            }
            | Self::Answer {
                generation,
                revision,
                ..
            }
            | Self::Candidate {
                generation,
                revision,
                ..
            }
            | Self::Error {
                generation,
                revision,
                ..
            }
            | Self::Close {
                generation,
                revision,
                ..
            } => (*generation, *revision),
        }
    }
}
struct Peer {
    generation: u64,
    revision: u64,
    connection: Arc<RTCPeerConnection>,
    answer: String,
}
impl Peer {
    fn attempt(&self) -> (u64, u64) {
        (self.generation, self.revision)
    }

    fn close(self, client_id: String, reason: &'static str) -> tokio::task::JoinHandle<()> {
        close_peer(
            self.connection,
            client_id,
            (self.generation, self.revision),
            reason,
        )
    }
}

const CLOSE_WARNING: Duration = Duration::from_secs(3);
const DISCONNECTED_LEASE: Duration = Duration::from_secs(30);

#[derive(Default)]
struct IceInbox {
    pending_candidates: HashMap<(String, u64, u64), Vec<RTCIceCandidateInit>>,
}
impl IceInbox {
    fn push(
        &mut self,
        client: &str,
        generation: u64,
        revision: u64,
        candidate: RTCIceCandidateInit,
    ) -> Result<()> {
        let k = (client.to_owned(), generation, revision);
        ensure!(
            self.pending_candidates.len() < 128 || self.pending_candidates.contains_key(&k),
            "ICE queue full"
        );
        let entries = self.pending_candidates.entry(k).or_default();
        if !entries
            .iter()
            .any(|item| item.candidate == candidate.candidate)
        {
            ensure!(entries.len() < 128, "too many ICE candidates");
            entries.push(candidate);
        }
        Ok(())
    }
    fn take(&mut self, client: &str, generation: u64, revision: u64) -> Vec<RTCIceCandidateInit> {
        let entries = self
            .pending_candidates
            .remove(&(client.to_owned(), generation, revision))
            .unwrap_or_default();
        self.pending_candidates
            .retain(|(c, g, r), _| c != client || (*g, *r) > (generation, revision));
        entries
    }
}

#[derive(Default)]
struct ClientPeer {
    active: Option<Peer>,
    inbox: IceInbox,
    retired: (u64, u64),
    closed: bool,
    last_signal: Option<Instant>,
}
impl ClientPeer {
    fn retire_attempt(
        &mut self,
        id: &str,
        attempt: (u64, u64),
        reason: &'static str,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let peer = self.active.take_if(|peer| peer.attempt() == attempt)?;
        if attempt >= self.retired {
            self.retired = attempt;
            self.closed = true;
        }
        self.inbox.take(id, attempt.0, attempt.1);
        Some(peer.close(id.to_owned(), reason))
    }

    fn replace_peer(&mut self, client_id: &str, next: Peer) -> Option<tokio::task::JoinHandle<()>> {
        let (generation, revision) = next.attempt();
        let old = self
            .active
            .replace(next)
            .filter(|old| old.generation != generation)?;
        tracing::info!(
            client_id,
            generation,
            rev = revision,
            old_gen = old.generation,
            old_rev = old.revision,
            "peer replace"
        );
        Some(old.close(client_id.to_owned(), "replaced"))
    }
}
pub(super) struct RemoteP2pTransport {
    store: Arc<MediaStore>,
    relay: Mutex<Option<UnboundedSender<String>>>,
    servers: Mutex<Vec<RTCIceServer>>,
    peers: Mutex<HashMap<String, Arc<tokio::sync::Mutex<ClientPeer>>>>,
}
impl RemoteP2pTransport {
    pub fn new(store: Arc<MediaStore>) -> Arc<Self> {
        Arc::new(Self {
            store,
            relay: Mutex::default(),
            servers: Mutex::default(),
            peers: Mutex::default(),
        })
    }
    pub fn set_relay_events(&self, sender: UnboundedSender<String>) {
        *self.relay.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender)
    }
    pub fn send_relay_frame(&self, frame: String) -> Result<()> {
        self.relay
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .ok_or_else(|| anyhow!("relay offline"))?
            .send(frame)?;
        Ok(())
    }
    fn signal(&self, id: &str, signal: RemoteP2pSignal) -> Result<()> {
        self.send_relay_frame(
            serde_json::json!({"kind":"p2p_signal","clientId":id,"signal":signal}).to_string(),
        )
    }
    pub fn update_ice_servers(&self, servers: Vec<RemoteIceServer>) {
        *self.servers.lock().unwrap_or_else(|e| e.into_inner()) = servers
            .into_iter()
            .filter_map(|mut server| {
                let authenticated = !server.username.is_empty() && !server.credential.is_empty();
                server.urls.retain(|raw| {
                    Url::parse_url(raw).is_ok_and(|url| match url.scheme {
                        SchemeType::Stun | SchemeType::Stuns => true,
                        SchemeType::Turn | SchemeType::Turns => authenticated,
                        _ => false,
                    })
                });
                (!server.urls.is_empty()).then_some(RTCIceServer {
                    urls: server.urls,
                    username: server.username,
                    credential: server.credential,
                })
            })
            .collect();
    }
    pub(super) fn configuration(&self) -> RTCConfiguration {
        RTCConfiguration {
            ice_servers: self
                .servers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            ice_transport_policy: RTCIceTransportPolicy::All,
            ..Default::default()
        }
    }
    pub async fn close_all(&self) {
        let all = std::mem::take(&mut *self.peers.lock().unwrap_or_else(|e| e.into_inner()));
        let mut closing = Vec::with_capacity(all.len());
        for (id, lane) in all {
            let mut state = lane.lock().await;
            state.retired = (u64::MAX, u64::MAX);
            state.closed = true;
            let peer = state.active.take();
            drop(state);
            if let Some(peer) = peer {
                closing.push(peer.close(id, "share-closed"));
            }
        }
        for task in closing {
            let _ = task.await;
        }
    }
    pub async fn handle_signal(
        self: &Arc<Self>,
        id: &str,
        signal: RemoteP2pSignal,
        on_close: impl FnOnce(),
    ) -> Result<()> {
        let lane = {
            let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            if peers.len() >= 64 && !peers.contains_key(id) {
                peers.retain(|_, lane| {
                    Arc::strong_count(lane) > 1
                        || lane.try_lock().map_or(true, |state| {
                            state.active.is_some()
                                || state
                                    .last_signal
                                    .is_some_and(|last| last.elapsed() < Duration::from_secs(120))
                        })
                });
            }
            peers.entry(id.to_owned()).or_default().clone()
        };
        let mut peers = lane.lock().await;
        let attempt = signal.attempt();
        let current = peers.active.as_ref();
        let closing = matches!(signal, RemoteP2pSignal::Close { .. });
        if attempt.0 == 0
            || attempt < peers.retired
            || (attempt == peers.retired && (!closing || peers.closed))
            || current.is_some_and(|p| attempt < (p.generation, p.revision))
        {
            return Ok(());
        }
        peers.last_signal = Some(Instant::now());
        let current = peers.active.as_ref();
        match signal {
            RemoteP2pSignal::Close {
                preserve_playback, ..
            } => {
                peers.retired = attempt;
                peers.closed = true;
                peers.inbox.take(id, attempt.0, attempt.1);
                let peer = peers.active.take();
                if !preserve_playback {
                    on_close();
                }
                drop(peers);
                if let Some(peer) = peer {
                    peer.close(id.to_owned(), "signaled");
                }
            }
            RemoteP2pSignal::Candidate {
                generation,
                revision,
                candidate,
            } => {
                if let Some(peer) = current {
                    if attempt == peer.attempt() {
                        add_candidate(&peer.connection, id, attempt, candidate).await?;
                        return Ok(());
                    }
                }
                candidate_event(id, attempt, &candidate, "received");
                let queued = peers.inbox.push(id, generation, revision, candidate);
                if queued.is_err() {
                    tracing::warn!(
                        client_id = id,
                        generation,
                        rev = revision,
                        "remote ICE inbox full"
                    );
                } else {
                    tracing::info!(
                        client_id = id,
                        generation,
                        rev = revision,
                        "remote ICE buffered"
                    );
                }
                queued?;
            }
            RemoteP2pSignal::Offer {
                sdp,
                generation,
                revision,
            } => {
                if let Some(peer) = current {
                    if (generation, revision) == (peer.generation, peer.revision) {
                        return self.signal(
                            id,
                            RemoteP2pSignal::Answer {
                                sdp: peer.answer.clone(),
                                generation,
                                revision,
                            },
                        );
                    }
                }
                if let Some(peer) = current.filter(|p| p.generation == generation) {
                    wait_to_restart(&peer.connection, Duration::from_secs(6)).await?;
                }
                let remote = RTCSessionDescription::offer(sdp)?;
                let connection = match current.filter(|p| p.generation == generation) {
                    Some(peer) => peer.connection.clone(),
                    None => {
                        let connection = self.create_peer(id).await?;
                        tracing::info!(client_id = id, generation, rev = revision, "peer create");
                        connection
                    }
                };
                let answer = tokio::time::timeout(Duration::from_secs(10), async {
                    connection.set_remote_description(remote).await?;
                    for candidate in peers.inbox.take(id, generation, revision) {
                        let _ = add_candidate(&connection, id, attempt, candidate).await;
                    }
                    let local = connection.create_answer(None).await?;
                    let (index, mid) = media_mid(&local)?;
                    self.trickle(&connection, id.to_owned(), attempt, index, mid);
                    let sdp = format!("{}{PROBE_SDP}\r\n", local.sdp);
                    connection.set_local_description(local).await?;
                    Ok::<_, anyhow::Error>(sdp)
                })
                .await;
                let sdp = match answer {
                    Ok(Ok(sdp)) => sdp,
                    failure => {
                        let error = negotiation_error(failure);
                        if error.to_string() == "ice_restart_while_gathering" {
                            return Err(error);
                        }
                        if peers
                            .active
                            .as_ref()
                            .is_some_and(|p| p.generation == generation)
                        {
                            peers.active = None;
                        }
                        peers.retired = attempt;
                        peers.closed = false;
                        close_peer(connection, id.to_owned(), attempt, "negotiation-failed");
                        return Err(error);
                    }
                };
                peers.replace_peer(
                    id,
                    Peer {
                        generation,
                        revision,
                        connection: connection.clone(),
                        answer: sdp.clone(),
                    },
                );
                watch_peer(&lane, &connection, id.to_owned(), attempt);
                let sent = self.signal(
                    id,
                    RemoteP2pSignal::Answer {
                        sdp,
                        generation,
                        revision,
                    },
                );
                drop(peers);
                sent?;
            }
            _ => {}
        }
        Ok(())
    }
    fn trickle(
        self: &Arc<Self>,
        connection: &RTCPeerConnection,
        client: String,
        (generation, revision): (u64, u64),
        index: u16,
        mid: String,
    ) {
        let weak = Arc::downgrade(self);
        connection.on_ice_candidate(Box::new(move |ice| {
            let Some(ice) = ice else {
                tracing::info!(
                    client_id = client,
                    generation,
                    rev = revision,
                    "ICE gathering complete"
                );
                return Box::pin(async {});
            };
            let family = address_family(&ice.address);
            tracing::info!(client_id = client, generation, rev = revision,
                kind = %ice.typ, protocol = %ice.protocol, family, "local ICE gathered");
            if let Some(owner) = weak.upgrade() {
                let result = (|| -> Result<()> {
                    let mut candidate = ice.to_json()?;
                    candidate.sdp_mid = Some(mid.clone());
                    candidate.sdp_mline_index = Some(index);
                    owner.signal(
                        &client,
                        RemoteP2pSignal::Candidate {
                            candidate,
                            generation,
                            revision,
                        },
                    )
                })();
                if let Err(error) = result {
                    tracing::warn!(client_id = client, generation, rev = revision,
                        err = %error, "local ICE send failed");
                }
            }
            Box::pin(async {})
        }));
    }

    async fn create_peer(&self, id: &str) -> Result<Arc<RTCPeerConnection>> {
        let pc = APIBuilder::new()
            .build()
            .new_peer_connection(self.configuration())
            .await?;
        let client = id.to_owned();
        let store = self.store.clone();
        pc.on_data_channel(Box::new(move |channel| {
            let client = client.clone();
            let store = store.clone();
            Box::pin(async move {
                if channel.label() == CHANNEL
                    && !channel.ordered()
                    && channel.max_retransmits() == Some(0)
                {
                    media_writer::attach(channel, client, store);
                } else {
                    let _ = channel.close().await;
                }
            })
        }));
        Ok(Arc::new(pc))
    }
}

fn media_mid(local: &RTCSessionDescription) -> Result<(u16, String)> {
    local
        .unmarshal()?
        .media_descriptions
        .iter()
        .enumerate()
        .find_map(|(index, media)| {
            (media.media_name.media == "application")
                .then(|| {
                    media
                        .attribute("mid")
                        .flatten()
                        .map(|mid| (index as u16, mid.to_owned()))
                })
                .flatten()
        })
        .ok_or_else(|| anyhow!("data channel SDP MID missing"))
}

fn address_family(address: &str) -> &'static str {
    match address.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => "v4",
        Ok(std::net::IpAddr::V6(_)) => "v6",
        _ => "unknown",
    }
}

fn candidate_event(
    id: &str,
    (generation, rev): (u64, u64),
    candidate: &RTCIceCandidateInit,
    stage: &'static str,
) {
    let parts: Vec<_> = candidate
        .candidate
        .split_ascii_whitespace()
        .take(8)
        .collect();
    let protocol = match parts.get(2) {
        Some(p) if p.eq_ignore_ascii_case("udp") => "udp",
        Some(p) if p.eq_ignore_ascii_case("tcp") => "tcp",
        _ => "unknown",
    };
    let kind = match parts.get(7) {
        Some(&kind @ ("host" | "srflx" | "prflx" | "relay")) => kind,
        _ => "unknown",
    };
    let family = address_family(parts.get(4).copied().unwrap_or_default());
    tracing::info!(
        client_id = id,
        generation,
        rev,
        stage,
        kind,
        protocol,
        family,
        "remote ICE"
    );
}

async fn add_candidate(
    connection: &RTCPeerConnection,
    id: &str,
    attempt: (u64, u64),
    candidate: RTCIceCandidateInit,
) -> Result<()> {
    candidate_event(id, attempt, &candidate, "received");
    match connection.add_ice_candidate(candidate).await {
        Ok(()) => tracing::info!(
            client_id = id,
            generation = attempt.0,
            rev = attempt.1,
            "remote ICE parsed and queued"
        ),
        Err(_) => {
            tracing::warn!(
                client_id = id,
                generation = attempt.0,
                rev = attempt.1,
                "remote ICE rejected"
            );
            return Err(anyhow!("remote ICE candidate rejected"));
        }
    }
    Ok(())
}

fn watch_peer(
    lane: &Arc<tokio::sync::Mutex<ClientPeer>>,
    connection: &Arc<RTCPeerConnection>,
    client_id: String,
    (generation, rev): (u64, u64),
) {
    let wake = Arc::new(tokio::sync::Notify::new());
    let ice_wake = wake.clone();
    let ice_id = client_id.clone();
    connection.on_ice_connection_state_change(Box::new(move |state| {
        tracing::info!(client_id = ice_id, generation, rev, %state, "ICE state");
        ice_wake.notify_one();
        Box::pin(async {})
    }));
    let pc_wake = wake.clone();
    let pc_id = client_id.clone();
    connection.on_peer_connection_state_change(Box::new(move |state| {
        tracing::info!(client_id = pc_id, generation, rev, %state, "peer state");
        pc_wake.notify_one();
        Box::pin(async {})
    }));
    let pair_id = client_id.clone();
    connection.sctp().transport().ice_transport().on_selected_candidate_pair_change(Box::new(move |pair| {
        let local_interface = if pair.local.related_address.is_empty() { &pair.local.address } else { &pair.local.related_address };
        tracing::info!(client_id = pair_id, generation, rev, %local_interface,
            local_family = address_family(&pair.local.address), remote_family = address_family(&pair.remote.address),
            local_kind = %pair.local.typ, remote_kind = %pair.remote.typ, protocol = %pair.local.protocol, "ICE pair selected");
        Box::pin(async {})
    }));
    let lane = Arc::downgrade(lane);
    let connection = Arc::downgrade(connection);
    tokio::spawn(async move {
        let mut disconnected = None;
        loop {
            let Some(pc) = connection.upgrade() else {
                return;
            };
            let Some(active) = lane.upgrade() else { return };
            let mut active = active.lock().await;
            if !active
                .active
                .as_ref()
                .is_some_and(|peer| peer.attempt() == (generation, rev))
            {
                return;
            }
            let ice = pc.ice_connection_state();
            let rtc = pc.connection_state();
            if let Some(reason) =
                retire_reason(&mut disconnected, ice, rtc, tokio::time::Instant::now())
            {
                active.retire_attempt(&client_id, (generation, rev), reason);
                return;
            }
            drop(active);
            drop(pc);
            tokio::select! {
                _ = wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    });
}

fn retire_reason(
    disconnected: &mut Option<tokio::time::Instant>,
    ice: RTCIceConnectionState,
    rtc: RTCPeerConnectionState,
    now: tokio::time::Instant,
) -> Option<&'static str> {
    if matches!(
        ice,
        RTCIceConnectionState::Failed | RTCIceConnectionState::Closed
    ) || matches!(
        rtc,
        RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
    ) {
        Some("terminal")
    } else if ice == RTCIceConnectionState::Disconnected
        || rtc == RTCPeerConnectionState::Disconnected
    {
        (now - *disconnected.get_or_insert(now) >= DISCONNECTED_LEASE).then_some("lease-expired")
    } else {
        *disconnected = None;
        None
    }
}

async fn await_close<T>(
    close: impl std::future::Future<Output = T>,
    warning_after: Duration,
    warn: impl FnOnce(),
) -> T {
    tokio::pin!(close);
    tokio::select! {
        result = &mut close => result,
        _ = tokio::time::sleep(warning_after) => {
            warn();
            close.await
        }
    }
}

fn close_peer(
    connection: Arc<RTCPeerConnection>,
    client_id: String,
    (generation, rev): (u64, u64),
    reason: &'static str,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let started = Instant::now();
        tracing::info!(client_id, generation, rev, reason, "peer close-start");
        let result = await_close(close_connection(&connection), CLOSE_WARNING, || {
            tracing::warn!(
                client_id,
                generation,
                rev,
                reason,
                "peer close still running after 3 seconds"
            );
        })
        .await;
        tracing::info!(client_id, generation, rev, reason, elapsed_ms = started.elapsed().as_millis() as u64,
            err = ?result.err(), "peer close-end");
    })
}

async fn wait_to_restart(connection: &RTCPeerConnection, limit: Duration) -> Result<()> {
    await_gathering(connection, limit)
        .await
        .map_err(|_| anyhow!("ice_restart_while_gathering"))
}

async fn await_gathering(
    connection: &RTCPeerConnection,
    limit: Duration,
) -> std::result::Result<(), tokio::time::error::Elapsed> {
    if connection.ice_gathering_state() == RTCIceGatheringState::Gathering {
        tokio::time::timeout(limit, async {
            connection.gathering_complete_promise().await.recv().await;
        })
        .await?;
    }
    Ok(())
}

async fn close_connection(connection: &RTCPeerConnection) -> webrtc::error::Result<()> {
    // ICE 0.17 can add late gathered sockets after its agent has closed.
    let _ = await_gathering(connection, Duration::from_secs(15)).await;
    connection.close().await
}

fn negotiation_error(
    failure: std::result::Result<Result<String>, tokio::time::error::Elapsed>,
) -> anyhow::Error {
    match failure {
        Ok(Err(error))
            if error.chain().any(|cause| {
                matches!(
                    cause.downcast_ref::<webrtc::Error>(),
                    Some(webrtc::Error::Ice(
                        webrtc::ice::Error::ErrRestartWhenGathering
                    ))
                )
            }) =>
        {
            anyhow!("ice_restart_while_gathering")
        }
        Ok(Err(error)) => error.context("negotiation failed"),
        _ => anyhow!("negotiation timed out"),
    }
}

#[cfg(test)]
#[path = "remote_p2p_transport.test.rs"]
mod tests;
