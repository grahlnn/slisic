use super::*;
use futures_util::future::BoxFuture;
use tokio::sync::mpsc::{self, Sender};

#[derive(Default)]
pub(super) struct SignalLanes(HashMap<String, Sender<BoxFuture<'static, ()>>>);

pub(super) enum RelayLane {
    Inline,
    Rpc,
    Signal(String),
}

impl SignalLanes {
    pub(super) fn dispatch(&mut self, lane: RelayLane, job: BoxFuture<'static, ()>) {
        use mpsc::error::TrySendError;
        let client = match lane {
            RelayLane::Rpc => {
                task::spawn(job);
                return;
            }
            RelayLane::Signal(client) => client,
            RelayLane::Inline => unreachable!("inline message"),
        };
        let job = match self.0.get(&client) {
            Some(lane) => match lane.try_send(job) {
                Ok(()) => return,
                Err(TrySendError::Closed(job)) => job,
                Err(TrySendError::Full(_)) => {
                    log::warn!(target: REMOTE_SHARE_LOG_TARGET, "remote relay signal queue full");
                    return;
                }
            },
            None => job,
        };
        self.0.retain(|_, lane| !lane.is_closed());
        let (tx, mut rx) = mpsc::channel::<BoxFuture<'static, ()>>(128);
        let _ = tx.try_send(job);
        self.0.insert(client, tx);
        task::spawn(async move {
            while let Ok(Some(job)) = timeout(Duration::from_secs(60), rx.recv()).await {
                job.await;
            }
            rx.close();
            while let Ok(job) = rx.try_recv() {
                job.await;
            }
        });
    }
}
#[derive(Debug, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(super) enum RemoteRelayInbound {
    HostChallenge {
        nonce: String,
        expires_at: u64,
    },
    HostRejected {
        reason: String,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        ownership_revision: Option<u64>,
    },
    Hello {
        role: String,
        code: String,
        #[serde(default)]
        ownership_revision: Option<u64>,
        #[serde(default)]
        ice_servers: Vec<RemoteIceServer>,
    },
    PeerState {
        client_connected: bool,
        ice_servers: Option<Vec<RemoteIceServer>>,
    },
    RpcRequest {
        id: String,
        method: String,
        #[serde(default)]
        client_id: Option<String>,
        #[serde(default)]
        params: serde_json::Value,
    },
    P2pSignal {
        #[serde(default)]
        client_id: Option<String>,
        signal: RemoteP2pSignal,
    },
}

impl RemoteRelayInbound {
    pub(super) fn lane(&self) -> RelayLane {
        match self {
            Self::RpcRequest { .. } => RelayLane::Rpc,
            Self::P2pSignal { client_id, .. } => {
                RelayLane::Signal(normalize_remote_client_id(client_id.as_deref()))
            }
            _ => RelayLane::Inline,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum RemoteRelayOutbound {
    HostProof {
        host_id: String,
        public_key: String,
        code: String,
        connection_epoch: u64,
        signature: String,
    },
    RpcResponse {
        id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    P2pSignal {
        client_id: String,
        signal: RemoteP2pSignal,
    },
    HostPing {},
}

pub(super) async fn run_remote_relay_host(runtime: Arc<RemoteShareRuntime>) {
    loop {
        if runtime.has_pending_ownership_change() {
            let _ = runtime.reconcile_pending_ownership_change().await;
        }
        let status = match runtime.status() {
            Ok(status) => status,
            Err(error) => {
                log::warn!(
                    target: REMOTE_SHARE_LOG_TARGET,
                    "remote_share_relay_state_failed error=\"{}\"",
                    error.message
                );
                sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
                continue;
            }
        };
        if !status.enabled {
            sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
            continue;
        }
        let url = remote_relay_host_url(&status.code);
        match connect_async(&url).await {
            Ok((socket, _)) => {
                match serve_remote_relay_socket(Arc::clone(&runtime), socket, status.code).await {
                    Ok(()) => {}
                    Err(error) if is_expected_remote_relay_disconnect(&error) => {}
                    Err(error) => {
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_share_relay_disconnected error=\"{}\"",
                            error
                        );
                    }
                }
            }
            Err(error) => {
                log::warn!(
                    target: REMOTE_SHARE_LOG_TARGET,
                    "remote_share_relay_connect_failed error=\"{}\"",
                    error
                );
            }
        }
        sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
    }
}

async fn serve_remote_relay_socket(
    runtime: Arc<RemoteShareRuntime>,
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    active_code: String,
) -> Result<()> {
    let (mut sink, mut stream) = socket.split();
    let (outbound_tx, mut outbound_rx) = unbounded_channel::<String>();
    runtime.p2p_transport.set_relay_events(outbound_tx.clone());
    let connected_at = Instant::now();
    let connection_epoch = current_epoch_micros();
    let mut client_connected = false;
    let mut signals = SignalLanes::default();
    let mut heartbeat = interval(REMOTE_RELAY_HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !runtime
                    .relay_session_still_current(&active_code)
                    .map_err(|error| anyhow!(error.message))?
                {
                    return Err(anyhow!("remote relay share state changed"));
                }
                if !client_connected && connected_at.elapsed() >= REMOTE_RELAY_IDLE_REFRESH_INTERVAL {
                    return Err(anyhow!("remote relay idle connection refresh requested"));
                }
                let ping = serde_json::to_string(&RemoteRelayOutbound::HostPing {})?;
                await_remote_relay_write(
                    sink.send(Message::Text(ping.into())),
                    REMOTE_RELAY_WRITE_TIMEOUT,
                ).await?;
            }
            outbound = outbound_rx.recv() => {
                let Some(outbound) = outbound else {
                    return Err(anyhow!("remote relay outbound channel closed"));
                };
                await_remote_relay_write(
                    sink.send(Message::Text(outbound.into())),
                    REMOTE_RELAY_WRITE_TIMEOUT,
                ).await?;
            }
            message = stream.next() => {
                let Some(message) = message else {
                    return Ok(());
                };
                let message = message?;
                if !message.is_text() {
                    continue;
                }
                let text = message.into_text()?;
                let inbound = match serde_json::from_str::<RemoteRelayInbound>(&text) {
                    Ok(inbound) => inbound,
                    Err(error) => {
                        log::warn!(target: REMOTE_SHARE_LOG_TARGET, "remote_share_relay_message_ignored reason=invalid_json error={error}");
                        continue;
                    }
                };
                if let RemoteRelayInbound::PeerState { client_connected: online, .. } = &inbound {
                    client_connected = *online;
                }
                let lane = inbound.lane();
                if !matches!(lane, RelayLane::Inline) {
                    let runtime = Arc::clone(&runtime);
                    let code = active_code.clone();
                    let respond = outbound_tx.clone();
                    signals.dispatch(lane, Box::pin(async move {
                        if let Some(response) = handle_remote_relay_message(runtime, inbound, &code, connection_epoch).await {
                            let _ = respond.send(response);
                        }
                    }));
                    continue;
                }
                let Some(response) = handle_remote_relay_message(
                    Arc::clone(&runtime),
                    inbound,
                    &active_code,
                    connection_epoch,
                ).await else {
                    continue;
                };
                await_remote_relay_write(
                    sink.send(Message::Text(response.into())),
                    REMOTE_RELAY_WRITE_TIMEOUT,
                ).await?;
            }
        }
    }
}

pub(super) async fn await_remote_relay_write<F, T, E>(operation: F, max_wait: Duration) -> Result<T>
where
    F: Future<Output = std::result::Result<T, E>>,
    E: std::fmt::Display,
{
    match timeout(max_wait, operation).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(anyhow!(error.to_string())),
        Err(_) => Err(anyhow!("remote relay write timed out")),
    }
}

fn is_expected_remote_relay_disconnect(error: &anyhow::Error) -> bool {
    let message = error.to_string();
    matches!(
        message.as_str(),
        "remote relay idle connection refresh requested" | "remote relay share state changed"
    )
}

async fn handle_remote_relay_message(
    runtime: Arc<RemoteShareRuntime>,
    inbound: RemoteRelayInbound,
    active_code: &str,
    connection_epoch: u64,
) -> Option<String> {
    let outbound = match inbound {
        RemoteRelayInbound::HostChallenge { nonce, expires_at } => {
            if current_epoch_millis() > expires_at {
                return None;
            }
            let settings = runtime.lock_settings().ok()?.clone();
            if settings.code != active_code {
                return None;
            }
            let identity = settings.host_identity().ok()?;
            Some(RemoteRelayOutbound::HostProof {
                host_id: identity.host_id(),
                public_key: identity.encoded_public_key(),
                code: active_code.to_owned(),
                connection_epoch,
                signature: identity.sign_host_challenge(&nonce, active_code, connection_epoch),
            })
        }
        RemoteRelayInbound::HostRejected {
            reason,
            code,
            ownership_revision,
        } => {
            if reason == "ownership_mismatch" {
                if let (Some(code), Some(revision)) = (code, ownership_revision) {
                    if let Err(error) = runtime
                        .apply_confirmed_ownership(code, revision, None)
                        .await
                    {
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_share_ownership_reconcile_failed error=\"{}\"",
                            error.message
                        );
                    }
                }
            } else {
                log::warn!(
                    target: REMOTE_SHARE_LOG_TARGET,
                    "remote_share_host_rejected reason=\"{}\"",
                    reason
                );
            }
            return None;
        }
        RemoteRelayInbound::Hello {
            role,
            code,
            ownership_revision,
            ice_servers,
        } => {
            let _ = role;
            if let Some(revision) = ownership_revision {
                if let Err(error) = runtime
                    .apply_confirmed_ownership(code, revision, None)
                    .await
                {
                    log::warn!(
                        target: REMOTE_SHARE_LOG_TARGET,
                        "remote_share_ownership_confirm_failed error=\"{}\"",
                        error.message
                    );
                }
            }
            apply_relay_ice_servers(&runtime.p2p_transport, Some(ice_servers));
            return None;
        }
        RemoteRelayInbound::PeerState { ice_servers, .. } => {
            apply_relay_ice_servers(&runtime.p2p_transport, ice_servers);
            return None;
        }
        RemoteRelayInbound::RpcRequest {
            id,
            method,
            client_id,
            params,
        } => {
            Some(handle_remote_relay_rpc(Arc::clone(&runtime), id, method, client_id, params).await)
        }
        RemoteRelayInbound::P2pSignal { client_id, signal } => {
            let client_id = normalize_remote_client_id(client_id.as_deref());
            let (signal_generation, signal_revision) = signal.attempt();
            match runtime
                .p2p_transport
                .handle_signal(&client_id, signal, || runtime.remove_client(&client_id))
                .await
            {
                Ok(()) => return None,
                Err(error) => Some(RemoteRelayOutbound::P2pSignal {
                    client_id,
                    signal: RemoteP2pSignal::Error {
                        reason: error.to_string(),
                        generation: signal_generation,
                        revision: signal_revision,
                    },
                }),
            }
        }
    };
    let outbound = outbound?;
    Some(serde_json::to_string(&outbound).unwrap_or_else(|error| {
        serde_json::json!({
            "kind": "rpc_response",
            "id": "serialization-error",
            "ok": false,
            "error": error.to_string(),
        })
        .to_string()
    }))
}

pub(super) fn apply_relay_ice_servers(
    transport: &RemoteP2pTransport,
    servers: Option<Vec<RemoteIceServer>>,
) {
    if let Some(servers) = servers {
        transport.update_ice_servers(servers);
    }
}

pub(super) fn relay_pong() -> serde_json::Value {
    serde_json::json!("pong")
}

async fn handle_remote_relay_rpc(
    runtime: Arc<RemoteShareRuntime>,
    id: String,
    method: String,
    client_id: Option<String>,
    params: serde_json::Value,
) -> RemoteRelayOutbound {
    let started = Instant::now();
    let client_id = normalize_remote_client_id(client_id.as_deref());
    log::debug!(
        target: REMOTE_SHARE_LOG_TARGET,
        "remote_share_relay_rpc_received method=\"{}\" client_id_len={}",
        method,
        client_id.len()
    );
    let result = match method.as_str() {
        "ping" => Ok(relay_pong()),
        "prefetch" => match parse_relay_params::<ReserveHint>(params) {
            Ok(hint) => {
                relay_json(runtime.apply_prefetch_reserve(&client_id, hint.revision, hint.tracks))
            }
            Err(error) => Err(error),
        },
        "bootstrap" => relay_json(runtime.handle_bootstrap(&client_id).await),
        "session.start" => match parse_relay_params(params) {
            Ok(request) => relay_json(runtime.handle_start(&client_id, request).await),
            Err(error) => Err(error),
        },
        "session.next" => match parse_relay_params(params) {
            Ok(request) => relay_json(runtime.handle_boundary(&client_id, request).await),
            Err(error) => Err(error),
        },
        "session.stop" => match parse_relay_params(params) {
            Ok(request) => relay_json(runtime.handle_stop(&client_id, request).await),
            Err(error) => Err(error),
        },
        _ => Err(RemoteShareError::not_found(format!(
            "unknown remote relay method `{method}`"
        ))),
    };

    let outbound = match result {
        Ok(data) => RemoteRelayOutbound::RpcResponse {
            id,
            ok: true,
            data: Some(data),
            error: None,
        },
        Err(error) => RemoteRelayOutbound::RpcResponse {
            id,
            ok: false,
            data: None,
            error: Some(error.message),
        },
    };
    let ok = matches!(outbound, RemoteRelayOutbound::RpcResponse { ok: true, .. });
    let elapsed_ms = started.elapsed().as_millis();
    if ok && elapsed_ms < 1000 {
        log::debug!(
            target: REMOTE_SHARE_LOG_TARGET,
            "remote_share_relay_rpc_finished method=\"{}\" ok=true elapsed_ms={}",
            method,
            elapsed_ms
        );
    } else if ok {
        log::info!(
            target: REMOTE_SHARE_LOG_TARGET,
            "remote_share_relay_rpc_finished method=\"{}\" ok=true elapsed_ms={}",
            method,
            elapsed_ms
        );
    } else {
        log::warn!(
            target: REMOTE_SHARE_LOG_TARGET,
            "remote_share_relay_rpc_finished method=\"{}\" ok=false elapsed_ms={}",
            method,
            elapsed_ms
        );
    }
    outbound
}

fn relay_json<T: Serialize>(result: RemoteResult<T>) -> RemoteResult<serde_json::Value> {
    result.and_then(|data| {
        serde_json::to_value(data).map_err(|error| RemoteShareError::internal(error.to_string()))
    })
}

fn parse_relay_params<T: DeserializeOwned>(params: serde_json::Value) -> RemoteResult<T> {
    serde_json::from_value(params)
        .map_err(|error| RemoteShareError::internal(format!("invalid relay params: {error}")))
}

pub(super) fn remote_relay_host_url(code: &str) -> String {
    let base = std::env::var(REMOTE_RELAY_HOST_URL_ENV)
        .unwrap_or_else(|_| DEFAULT_REMOTE_RELAY_HOST_URL.to_string());
    let separator = if base.contains('?') { '&' } else { '?' };
    format!("{base}{separator}code={code}")
}
