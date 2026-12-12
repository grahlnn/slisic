use super::{media_wire::CHANNEL, media_writer, remote_media::MediaStore};
use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;
use webrtc::{
    api::APIBuilder,
    ice::url::{SchemeType, Url},
    ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer},
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
};

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RemoteIceServer {
    urls: Vec<String>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    credential: String,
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
    Close,
}
struct Peer {
    generation: u64,
    revision: u64,
    connection: Arc<RTCPeerConnection>,
    answer: String,
}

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
struct Peers {
    active: HashMap<String, Peer>,
    inbox: IceInbox,
}
pub(super) struct RemoteP2pTransport {
    store: Arc<MediaStore>,
    relay: Mutex<Option<UnboundedSender<String>>>,
    servers: Mutex<Vec<RTCIceServer>>,
    peers: tokio::sync::Mutex<Peers>,
}
impl RemoteP2pTransport {
    pub fn new(store: Arc<MediaStore>) -> Arc<Self> {
        Arc::new(Self {
            store,
            relay: Mutex::default(),
            servers: Mutex::default(),
            peers: tokio::sync::Mutex::default(),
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
    fn configuration(&self) -> RTCConfiguration {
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
        let all = std::mem::take(&mut *self.peers.lock().await);
        for p in all.active.into_values() {
            let _ = p.connection.close().await;
        }
    }
    pub async fn handle_signal(self: &Arc<Self>, id: &str, signal: RemoteP2pSignal) -> Result<()> {
        let mut peers = self.peers.lock().await;
        let current = peers.active.get(id);
        match signal {
            RemoteP2pSignal::Close => {
                peers
                    .inbox
                    .pending_candidates
                    .retain(|(c, _, _), _| c != id);
                if let Some(peer) = peers.active.remove(id) {
                    peer.connection.close().await?;
                }
            }
            RemoteP2pSignal::Candidate {
                generation,
                revision,
                candidate,
            } => {
                if let Some(peer) = current {
                    if (generation, revision) < (peer.generation, peer.revision) {
                        return Ok(());
                    }
                    if (generation, revision) == (peer.generation, peer.revision) {
                        peer.connection.add_ice_candidate(candidate).await?;
                        return Ok(());
                    }
                }
                peers.inbox.push(id, generation, revision, candidate)?;
            }
            RemoteP2pSignal::Offer {
                sdp,
                generation,
                revision,
            } => {
                if let Some(peer) = current {
                    if (generation, revision) < (peer.generation, peer.revision) {
                        return Ok(());
                    }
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
                let remote = RTCSessionDescription::offer(sdp)?;
                let connection = match current.filter(|p| p.generation == generation) {
                    Some(peer) => peer.connection.clone(),
                    None => self.create_peer(id).await?,
                };
                let weak = Arc::downgrade(self);
                let client = id.to_owned();
                connection.on_ice_candidate(Box::new(move |ice| {
                    if let (Some(owner), Some(ice)) = (weak.upgrade(), ice) {
                        if let Ok(candidate) = ice.to_json() {
                            let _ = owner.signal(
                                &client,
                                RemoteP2pSignal::Candidate {
                                    candidate,
                                    generation,
                                    revision,
                                },
                            );
                        }
                    }
                    Box::pin(async {})
                }));
                let answer = tokio::time::timeout(Duration::from_secs(10), async {
                    connection.set_remote_description(remote).await?;
                    for candidate in peers.inbox.take(id, generation, revision) {
                        if let Err(error) = connection.add_ice_candidate(candidate).await {
                            log::warn!("rejected queued candidate: {error}")
                        }
                    }
                    let local = connection.create_answer(None).await?;
                    let sdp = local.sdp.clone();
                    connection.set_local_description(local).await?;
                    Ok::<_, anyhow::Error>(sdp)
                })
                .await;
                let sdp = match answer {
                    Ok(Ok(sdp)) => sdp,
                    failure => {
                        let _ = connection.close().await;
                        if peers
                            .active
                            .get(id)
                            .is_some_and(|p| p.generation == generation)
                        {
                            peers.active.remove(id);
                        }
                        return Err(anyhow!("negotiation failed: {failure:?}"));
                    }
                };
                let old = peers.active.insert(
                    id.to_owned(),
                    Peer {
                        generation,
                        revision,
                        connection,
                        answer: sdp.clone(),
                    },
                );
                let sent = self.signal(
                    id,
                    RemoteP2pSignal::Answer {
                        sdp,
                        generation,
                        revision,
                    },
                );
                drop(peers);
                if let Some(old) = old.filter(|p| p.generation != generation) {
                    let _ = old.connection.close().await;
                }
                sent?;
            }
            _ => {}
        }
        Ok(())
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

#[cfg(test)]
#[path = "remote_p2p_transport.test.rs"]
mod tests;
