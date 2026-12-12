mod first_slot;
use first_slot::*;
mod relay;
use relay::*;
mod playback;
use playback::*;
mod ownership;
use super::remote_media::{MediaStore, Prepared, Source, Timeline};
use crate::domain::player::model::PlaybackTrack;
use crate::domain::player::service::playback_loudness_plan_for_profile;
use crate::domain::playlist_playback::playable_index;
use crate::domain::playlist_playback::recommendation::AudioStyleSymbolicPlaybackSession;
#[cfg(not(test))]
use crate::domain::playlist_playback::recommendation::published_audio_style_model_snapshots_for_anchor;
#[cfg(not(test))]
use crate::domain::playlist_playback::service::{
    PlaylistPlaybackRecommendationMode, PlaylistPlaybackRecommendationRequest,
    load_random_playlist_playback_tracks, observe_playlist_playback_temporal_memory,
    peek_prepared_playlist_initial_track,
    propose_playlist_playback_queue_without_audio_style_model,
    propose_playlist_symbolic_next_track,
};
use crate::domain::playlists::model::PlayListListView;
use crate::domain::playlists::repo as playlist_repo;
use crate::domain::remote_host_identity::RemoteHostIdentity;
use ownership::*;

use crate::domain::remote_p2p_transport::{RemoteIceServer, RemoteP2pSignal, RemoteP2pTransport};
use crate::utils::binaries::{ManagedBinary, ensure_managed_binary};
use anyhow::{Result, anyhow};
use appdb::Store;
use appdb::error::{DBError, classify_db_error};
use appdb::model::meta::ModelMeta;
use appdb::repository::Repo;
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use rand::RngExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use surrealdb::types::RecordId;
use surrealdb_types::SurrealValue;
use tauri::AppHandle;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::unbounded_channel;
use tokio::task;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tower_http::cors::{Any, CorsLayer};

const REMOTE_SHARE_LOG_TARGET: &str = "remote_share";
const REMOTE_SHARE_SETTINGS_RECORD_KEY: &str = "singleton";
const REMOTE_PAIRING_CODE_MAX_LEN: usize = 8;
const REMOTE_PAIRING_CODE_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const REMOTE_SHARE_PORT: u16 = 48_231;
const REMOTE_CANDIDATE_WINDOW_LIMIT: usize = 96;
const REMOTE_PREFETCH_MIN_FUTURE_TRACKS: usize = 1;
const REMOTE_PREFETCH_MAX_FUTURE_TRACKS: usize = 3;
const REMOTE_FIRST_SLOT_PREPARATION_CONCURRENCY: usize = 1;
const REMOTE_RELAY_HOST_URL_ENV: &str = "SLISIC_REMOTE_RELAY_HOST_URL";
const DEFAULT_REMOTE_RELAY_HOST_URL: &str = "wss://slisic-remote.grahlnn.com/ws/host";
const REMOTE_RELAY_RECONNECT_DELAY: Duration = Duration::from_secs(5);
const REMOTE_RELAY_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const REMOTE_RELAY_IDLE_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const REMOTE_RELAY_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const REMOTE_OWNERSHIP_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const REMOTE_CODE_OCCUPIED_ERROR: &str = "remote_code_occupied";
const REMOTE_CODE_NETWORK_REQUIRED_ERROR: &str = "remote_code_network_required";
const REMOTE_CODE_IDENTITY_REJECTED_ERROR: &str = "remote_code_identity_rejected";
const DEFAULT_REMOTE_CLIENT_ID: &str = "local";

static REMOTE_SHARE_RUNTIME: OnceLock<Arc<RemoteShareRuntime>> = OnceLock::new();
type RemoteResult<T> = std::result::Result<T, RemoteShareError>;

#[derive(Clone)]
struct RemoteShareRuntime {
    app: AppHandle,
    settings: Arc<Mutex<RemoteShareSettings>>,
    sessions: Arc<Mutex<RemoteShareSessions>>,
    media: Arc<MediaStore>,
    first_slot_mirror: Arc<RemoteFirstSlotMirror>,
    p2p_transport: Arc<RemoteP2pTransport>,
}

#[derive(Default)]
struct RemoteShareSessions {
    by_client: HashMap<String, RemoteShareSession>,
}

struct RemoteShareSession {
    commands: Arc<tokio::sync::Mutex<u64>>,
    connected: bool,
    playlist_name: Option<String>,
    current: Option<PlaybackTrack>,
    current_entry_id: Option<String>,
    queue: VecDeque<PlaybackTrack>,
    recently_played: Vec<PlaybackTrack>,
    symbolic_session: Arc<Mutex<AudioStyleSymbolicPlaybackSession>>,
    state: RemotePlaybackState,
    prefetch_target_tracks: usize,
    prefetch_revision: u32,
    queue_fill_in_progress: bool,
}

impl Default for RemoteShareSession {
    fn default() -> Self {
        Self {
            commands: Default::default(),
            connected: false,
            playlist_name: None,
            current: None,
            current_entry_id: None,
            queue: VecDeque::new(),
            recently_played: Vec::new(),
            symbolic_session: Arc::new(Mutex::new(AudioStyleSymbolicPlaybackSession::default())),
            state: RemotePlaybackState::Ready,
            prefetch_target_tracks: REMOTE_PREFETCH_MIN_FUTURE_TRACKS,
            prefetch_revision: 0,
            queue_fill_in_progress: false,
        }
    }
}

struct RemoteQueueFillPlan {
    current: PlaybackTrack,
    existing_queue: Vec<PlaybackTrack>,
    recent_history: Vec<PlaybackTrack>,
    symbolic_session: Arc<Mutex<AudioStyleSymbolicPlaybackSession>>,
    target_tracks: usize,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RemotePlaybackState {
    #[default]
    Ready,
    Preparing,
    Playing,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteConnectRequest {
    code: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteConnectResponse {
    connected: bool,
    code: String,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RemoteShareStatus {
    enabled: bool,
    code: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteStartRequest {
    order: u64,
    code: String,
    playlist_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSessionCommandRequest {
    order: u64,
    code: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSessionNextRequest {
    code: String,
    entry_id: String,
}
#[derive(Deserialize)]
struct ReserveHint {
    revision: u32,
    tracks: usize,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteBootstrapResponse {
    code: String,
    connected: bool,
    playlists: Vec<PlayListListView>,
    session: RemoteSessionView,
    timeline: RemoteTimeline,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteHealthResponse {
    service: &'static str,
    status: &'static str,
    code: String,
    enabled: bool,
    remote_page: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteSessionView {
    state: RemotePlaybackState,
    playlist_name: Option<String>,
    current: Option<RemoteTrackView>,
    queue_count: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemotePlaybackResponse {
    session: RemoteSessionView,
    timeline: RemoteTimeline,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteTimeline {
    epoch: u64,
    version: u8,
    entries: Vec<TimelineEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineEntry {
    id: String,
    track: RemoteTrackView,
    index: u32,
    gain_db: f32,
}

impl From<Timeline> for RemoteTimeline {
    fn from(snapshot: Timeline) -> Self {
        Self {
            epoch: snapshot.epoch,
            version: 3,
            entries: snapshot
                .entries
                .into_iter()
                .map(|entry| TimelineEntry {
                    id: entry.id,
                    track: RemoteTrackView::from_track(&entry.track),
                    index: entry.index,
                    gain_db: remote_audio_gain_db(&entry.track),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteTrackView {
    playlist_name: String,
    title: String,
    start_ms: u32,
    end_ms: u32,
    duration_ms: u32,
}

pub async fn initialize_runtime(app: AppHandle) -> Result<()> {
    install_remote_tls_crypto_provider();
    let settings = ensure_remote_share_settings()
        .await
        .map_err(|error| anyhow!(error.message))?;
    let host_identity = settings
        .host_identity()
        .map_err(|error| anyhow!(error.message))?;
    log::info!(
        target: REMOTE_SHARE_LOG_TARGET,
        "remote_share_host_identity_ready host_id=\"{}\" public_key=\"{}\"",
        host_identity.host_id(),
        host_identity.encoded_public_key()
    );

    let media = MediaStore::new();
    let p2p_transport = RemoteP2pTransport::new(media.clone());

    let first_slot_mirror = Arc::new(RemoteFirstSlotMirror::new(app.clone(), Arc::clone(&media)));
    let mirror_should_catch_up = settings.enabled;
    let runtime = Arc::new(RemoteShareRuntime {
        app,
        settings: Arc::new(Mutex::new(settings)),
        sessions: Arc::new(Mutex::new(RemoteShareSessions::default())),
        media,
        first_slot_mirror: Arc::clone(&first_slot_mirror),
        p2p_transport,
    });
    if REMOTE_SHARE_RUNTIME.set(Arc::clone(&runtime)).is_err() {
        log::warn!(
            target: REMOTE_SHARE_LOG_TARGET,
            "remote_share_runtime_init_skipped reason=already_initialized"
        );
        return Ok(());
    }

    if mirror_should_catch_up {
        first_slot_mirror.refresh_all();
    }

    let gateway_runtime = Arc::clone(&runtime);
    tauri::async_runtime::spawn(async move {
        if let Err(error) = serve_remote_share_gateway(gateway_runtime).await {
            log::error!(
                target: REMOTE_SHARE_LOG_TARGET,
                "remote_share_gateway_failed error=\"{}\"",
                error
            );
        }
    });

    tauri::async_runtime::spawn(run_remote_relay_host(runtime));
    Ok(())
}

#[cfg(not(test))]
pub(crate) fn notify_first_slot_changed(playlist_name: &str) {
    let Some(runtime) = REMOTE_SHARE_RUNTIME.get() else {
        return;
    };
    let enabled = runtime
        .settings
        .lock()
        .map(|settings| settings.enabled)
        .unwrap_or(false);
    if enabled {
        runtime
            .first_slot_mirror
            .refresh_playlist(playlist_name.to_string());
    }
}

#[cfg(test)]
pub(crate) fn notify_first_slot_changed(_playlist_name: &str) {}

fn install_remote_tls_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

async fn serve_remote_share_gateway(runtime: Arc<RemoteShareRuntime>) -> Result<()> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), REMOTE_SHARE_PORT);
    let app = Router::new()
        .route("/", get(remote_share_health))
        .route("/api/connect", post(connect_remote_share))
        .route("/api/bootstrap", get(bootstrap_remote_share))
        .route("/api/session/start", post(start_remote_session))
        .route("/api/session/stop", post(stop_remote_session))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods([Method::GET, Method::POST])
                .allow_headers(Any),
        )
        .with_state(Arc::clone(&runtime));
    let listener = TcpListener::bind(addr).await?;
    log::info!(
        target: REMOTE_SHARE_LOG_TARGET,
        "remote_share_gateway_started addr=\"{}\" code_len={}",
        addr,
        runtime
            .status()
            .map_err(|error| anyhow!(error.message))?
            .code
            .len()
    );
    axum::serve(listener, app).await?;
    Ok(())
}

async fn remote_share_health(
    State(runtime): State<Arc<RemoteShareRuntime>>,
) -> RemoteResult<Json<RemoteHealthResponse>> {
    let status = runtime.status()?;
    Ok(Json(RemoteHealthResponse {
        service: "slisic_remote_share",
        status: "ok",
        code: status.code,
        enabled: status.enabled,
        remote_page: "http://127.0.0.1:4177/remote",
    }))
}

#[tauri::command]
#[specta::specta]
pub fn get_remote_share_status() -> std::result::Result<RemoteShareStatus, String> {
    remote_runtime()?.status().map_err(|error| error.message)
}

#[tauri::command]
#[specta::specta]
pub async fn set_remote_share_enabled(
    enabled: bool,
) -> std::result::Result<RemoteShareStatus, String> {
    remote_runtime()?
        .set_enabled(enabled)
        .await
        .map_err(|error| error.message)
}

#[tauri::command]
#[specta::specta]
pub async fn set_remote_share_code(code: String) -> std::result::Result<RemoteShareStatus, String> {
    remote_runtime()?
        .set_code(code)
        .await
        .map_err(|error| error.message)
}

async fn connect_remote_share(
    State(runtime): State<Arc<RemoteShareRuntime>>,
    Json(request): Json<RemoteConnectRequest>,
) -> RemoteResult<Json<RemoteConnectResponse>> {
    Ok(Json(
        runtime.handle_connect(DEFAULT_REMOTE_CLIENT_ID, request)?,
    ))
}

async fn bootstrap_remote_share(
    State(runtime): State<Arc<RemoteShareRuntime>>,
) -> RemoteResult<Json<RemoteBootstrapResponse>> {
    Ok(Json(
        runtime.handle_bootstrap(DEFAULT_REMOTE_CLIENT_ID).await?,
    ))
}

async fn start_remote_session(
    State(runtime): State<Arc<RemoteShareRuntime>>,
    Json(request): Json<RemoteStartRequest>,
) -> RemoteResult<Json<RemotePlaybackResponse>> {
    Ok(Json(
        runtime
            .handle_start(DEFAULT_REMOTE_CLIENT_ID, request)
            .await?,
    ))
}

async fn stop_remote_session(
    State(runtime): State<Arc<RemoteShareRuntime>>,
    Json(request): Json<RemoteSessionCommandRequest>,
) -> RemoteResult<Json<RemotePlaybackResponse>> {
    Ok(Json(
        runtime
            .handle_stop(DEFAULT_REMOTE_CLIENT_ID, request)
            .await?,
    ))
}

impl RemoteShareRuntime {
    fn lock_settings(&self) -> RemoteResult<std::sync::MutexGuard<'_, RemoteShareSettings>> {
        self.settings
            .lock()
            .map_err(|_| RemoteShareError::internal("remote share settings lock is poisoned"))
    }

    fn lock_sessions(&self) -> RemoteResult<std::sync::MutexGuard<'_, RemoteShareSessions>> {
        self.sessions
            .lock()
            .map_err(|_| RemoteShareError::internal("remote share sessions lock is poisoned"))
    }

    fn status(&self) -> RemoteResult<RemoteShareStatus> {
        let settings = self.lock_settings()?;
        Ok(RemoteShareStatus {
            enabled: settings.enabled,
            code: settings.code.clone(),
        })
    }

    fn relay_session_still_current(&self, active_code: &str) -> RemoteResult<bool> {
        let settings = self.lock_settings()?;
        Ok(settings.enabled && settings.code == active_code)
    }

    fn clear_sessions(&self) -> RemoteResult<()> {
        let mut sessions = self.lock_sessions()?;
        sessions.by_client.clear();
        self.media.clear();
        Ok(())
    }

    fn remove_client(&self, client_id: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.by_client.remove(client_id);
        }
        self.media.remove(client_id);
    }

    fn ensure_code(&self, code: &str) -> RemoteResult<String> {
        let code = normalize_remote_pairing_code(code)?;
        let settings = self.lock_settings()?;
        if !settings.enabled {
            return Err(RemoteShareError::unauthorized("remote share is disabled"));
        }
        if settings.code == code {
            Ok(settings.code.clone())
        } else {
            Err(RemoteShareError::unauthorized("invalid remote share code"))
        }
    }
}
fn session_connected(runtime: &RemoteShareRuntime, client_id: &str) -> RemoteResult<bool> {
    Ok(runtime
        .lock_sessions()?
        .by_client
        .get(client_id)
        .map(|session| session.connected)
        .unwrap_or(false))
}

fn remote_runtime() -> std::result::Result<Arc<RemoteShareRuntime>, String> {
    REMOTE_SHARE_RUNTIME
        .get()
        .cloned()
        .ok_or_else(|| "remote share runtime is not initialized".to_string())
}

fn current_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn current_epoch_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros()
        .min(u64::MAX as u128) as u64
}

fn normalize_remote_client_id(client_id: Option<&str>) -> String {
    client_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_REMOTE_CLIENT_ID)
        .to_string()
}

fn escape_remote_log_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Debug)]
struct RemoteShareError {
    status: StatusCode,
    message: String,
}

impl RemoteShareError {
    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }
}

impl From<anyhow::Error> for RemoteShareError {
    fn from(error: anyhow::Error) -> Self {
        Self::internal(error.to_string())
    }
}

impl From<surrealdb::Error> for RemoteShareError {
    fn from(error: surrealdb::Error) -> Self {
        Self::internal(error.to_string())
    }
}

impl IntoResponse for RemoteShareError {
    fn into_response(self) -> Response {
        let body = Json(serde_json::json!({
            "error": self.message,
        }));
        let mut response = body.into_response();
        *response.status_mut() = self.status;
        response.headers_mut().insert(
            "cache-control",
            HeaderValue::from_static("no-store, max-age=0"),
        );
        response
    }
}

#[cfg(test)]
#[path = "remote_share.test.rs"]
mod tests;
