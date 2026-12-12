use super::*;
struct RemoteInitialTrack {
    track: PlaybackTrack,
    snapshot: playable_index::PlaylistPlayableIndexSnapshot,
}

#[cfg(not(test))]
async fn resolve_remote_initial_track(
    app: &AppHandle,
    playlist_name: &str,
) -> Result<RemoteInitialTrack> {
    let Some((track, snapshot)) = peek_prepared_playlist_initial_track(app, playlist_name).await?
    else {
        return Err(anyhow!(
            "remote first-slot media cargo is preparing for playlist `{playlist_name}`"
        ));
    };
    Ok(RemoteInitialTrack { track, snapshot })
}

#[cfg(test)]
async fn resolve_remote_initial_track(
    _app: &AppHandle,
    playlist_name: &str,
) -> Result<RemoteInitialTrack> {
    Err(anyhow!(
        "remote first-slot media cargo is preparing for playlist `{playlist_name}`"
    ))
}

#[cfg(not(test))]
async fn propose_remote_next_track(
    app: &AppHandle,
    symbolic_session: &Arc<Mutex<AudioStyleSymbolicPlaybackSession>>,
    current: &PlaybackTrack,
    recently_played: &[PlaybackTrack],
    blocked_tracks: &[PlaybackTrack],
) -> Result<Option<PlaybackTrack>> {
    let candidates = load_random_playlist_playback_tracks(
        app,
        &current.playlist_name,
        REMOTE_CANDIDATE_WINDOW_LIMIT,
    )
    .await?;
    let snapshots = published_audio_style_model_snapshots_for_anchor(current);
    if !snapshots.is_empty() {
        match propose_playlist_symbolic_next_track(
            symbolic_session,
            snapshots,
            current.clone(),
            candidates.clone(),
            recently_played.to_vec(),
        )
        .await
        {
            Ok(next) => {
                if !blocked_tracks
                    .iter()
                    .any(|blocked| same_remote_track(blocked, &next.track))
                {
                    symbolic_session
                        .lock()
                        .map_err(|_| anyhow!("remote symbolic playback session lock poisoned"))?
                        .commit_proposal()
                        .map_err(|error| anyhow!(error))?;
                    return Ok(Some(next.track));
                }
                symbolic_session
                    .lock()
                    .map_err(|_| anyhow!("remote symbolic playback session lock poisoned"))?
                    .rollback_proposal()
                    .map_err(|error| anyhow!(error))?;
            }
            Err(error) => {
                log::warn!(
                    target: REMOTE_SHARE_LOG_TARGET,
                    "remote symbolic traversal unavailable playlist=\"{}\" anchor_title=\"{}\" reason=\"{}\" fallback=random_candidate",
                    escape_remote_log_value(&current.playlist_name),
                    escape_remote_log_value(&current.music_name),
                    escape_remote_log_value(&error.to_string())
                );
            }
        }
    }

    let request = PlaylistPlaybackRecommendationRequest {
        playlist_name: current.playlist_name.clone(),
        current_track: current.clone(),
        candidates,
        recently_played_tracks: recently_played.to_vec(),
    };
    let queue = propose_playlist_playback_queue_without_audio_style_model(
        request,
        PlaylistPlaybackRecommendationMode::KeepCurrent,
    );
    Ok(queue.into_iter().skip(1).find(|candidate| {
        !blocked_tracks
            .iter()
            .any(|blocked| same_remote_track(blocked, candidate))
    }))
}

#[cfg(not(test))]
async fn propose_remote_queue_suffix(
    app: &AppHandle,
    symbolic_session: &Arc<Mutex<AudioStyleSymbolicPlaybackSession>>,
    current: &PlaybackTrack,
    existing_queue: &[PlaybackTrack],
    recently_played: &[PlaybackTrack],
    target_tracks: usize,
) -> Result<Vec<PlaybackTrack>> {
    let target_tracks = target_tracks.clamp(
        REMOTE_PREFETCH_MIN_FUTURE_TRACKS,
        REMOTE_PREFETCH_MAX_FUTURE_TRACKS,
    );
    let mut frontier = existing_queue.to_vec();
    let existing_len = frontier.len();
    let mut planned_history = recently_played.to_vec();
    for track in &frontier {
        observe_remote_recent_track(&mut planned_history, track.clone());
    }
    while frontier.len() < target_tracks {
        let anchor = frontier.last().unwrap_or(current);
        observe_remote_recent_track(&mut planned_history, anchor.clone());
        let mut blocked_tracks = Vec::with_capacity(frontier.len() + 1);
        blocked_tracks.push(current.clone());
        blocked_tracks.extend(frontier.iter().cloned());
        let next = propose_remote_next_track(
            app,
            symbolic_session,
            anchor,
            &planned_history,
            &blocked_tracks,
        )
        .await?;
        let Some(next) = next else {
            break;
        };
        frontier.push(next);
    }
    Ok(frontier.drain(existing_len..).collect())
}

#[cfg(test)]
async fn propose_remote_queue_suffix(
    _app: &AppHandle,
    _symbolic_session: &Arc<Mutex<AudioStyleSymbolicPlaybackSession>>,
    _current: &PlaybackTrack,
    _existing_queue: &[PlaybackTrack],
    _recently_played: &[PlaybackTrack],
    _target_tracks: usize,
) -> Result<Vec<PlaybackTrack>> {
    Ok(Vec::new())
}

#[cfg(test)]
async fn load_random_playlist_playback_tracks(
    _app: &AppHandle,
    _playlist_name: &str,
    _limit: usize,
) -> Result<Vec<PlaybackTrack>> {
    Ok(Vec::new())
}

impl RemoteShareRuntime {
    fn session_view(&self, client_id: &str) -> RemoteResult<RemoteSessionView> {
        let sessions = self.lock_sessions()?;
        Ok(sessions
            .by_client
            .get(client_id)
            .map(RemoteShareSession::view)
            .unwrap_or_else(|| RemoteShareSession::default().view()))
    }

    pub(super) fn handle_connect(
        &self,
        client_id: &str,
        request: RemoteConnectRequest,
    ) -> RemoteResult<RemoteConnectResponse> {
        let code = self.ensure_code(&request.code)?;
        self.media.prepare(client_id)?;
        let mut sessions = self.lock_sessions()?;
        sessions
            .by_client
            .entry(client_id.to_string())
            .or_default()
            .connected = true;
        Ok(RemoteConnectResponse {
            connected: true,
            code,
        })
    }

    pub(super) async fn handle_bootstrap(
        &self,
        client_id: &str,
    ) -> RemoteResult<RemoteBootstrapResponse> {
        let playlists = playlist_repo::list_playlists().await?;
        let session = self.session_view(client_id)?;
        let status = self.status()?;
        let timeline = self
            .media
            .snapshot(client_id)
            .or_else(|_| self.media.prepare(client_id))?;
        Ok(RemoteBootstrapResponse {
            code: status.code,
            connected: status.enabled && session_connected(self, client_id)?,
            playlists,
            session,
            timeline: timeline.into(),
        })
    }

    async fn command(
        &self,
        id: &str,
        order: u64,
    ) -> RemoteResult<tokio::sync::OwnedMutexGuard<u64>> {
        let serial = self
            .lock_sessions()?
            .by_client
            .entry(id.to_owned())
            .or_default()
            .commands
            .clone();
        let mut previous = serial.lock_owned().await;
        if order <= *previous {
            return Err(RemoteShareError::unavailable("command superseded"));
        }
        *previous = order;
        Ok(previous)
    }
    pub(super) async fn handle_start(
        &self,
        client_id: &str,
        request: RemoteStartRequest,
    ) -> RemoteResult<RemotePlaybackResponse> {
        self.ensure_code(&request.code)?;
        let _order = self.command(client_id, request.order).await?;
        let epoch = self.media.prepare(client_id)?.epoch;
        {
            let mut sessions = self.lock_sessions()?;
            let session = sessions.by_client.entry(client_id.to_string()).or_default();
            session.connected = true;
            session.playlist_name = Some(request.playlist_name.clone());
            session.current = None;
            session.current_entry_id = None;
            session.queue.clear();
            session.recently_played.clear();
            session.reset_symbolic_session()?;
            session.queue_fill_in_progress = false;
            session.state = RemotePlaybackState::Preparing;
        }

        let initial = match resolve_remote_initial_track(&self.app, &request.playlist_name).await {
            Ok(initial) => initial,
            Err(error) => {
                self.reset_to_ready(client_id)?;
                return Err(RemoteShareError::unavailable(error.to_string()));
            }
        };
        let prepared = match self
            .first_slot_mirror
            .prepared_for_start(&request.playlist_name, &initial.snapshot)
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                self.reset_to_ready(client_id)?;
                return Err(error);
            }
        };
        let timeline =
            match self
                .media
                .publish_start(client_id, epoch, initial.track.clone(), prepared)
            {
                Ok(timeline) => timeline,
                Err(error) => {
                    self.reset_to_ready(client_id)?;
                    return Err(RemoteShareError::unavailable(error.to_string()));
                }
            };
        let response = match self.commit_playback(
            client_id,
            request.playlist_name.clone(),
            initial.track.clone(),
            Vec::new(),
            timeline,
        ) {
            Ok(response) => response,
            Err(error) => {
                self.reset_to_ready(client_id)?;
                let _ = self.media.prepare(client_id);
                return Err(error);
            }
        };
        let consumed = match playable_index::consume_playlist_source(&initial.snapshot) {
            Ok(consumed) => consumed,
            Err(error) => {
                self.reset_to_ready(client_id)?;
                let _ = self.media.prepare(client_id);
                return Err(RemoteShareError::unavailable(error.to_string()));
            }
        };
        if !consumed {
            self.reset_to_ready(client_id)?;
            let _ = self.media.prepare(client_id);
            return Err(RemoteShareError::unavailable(
                "remote first-slot credential changed before consumption",
            ));
        }
        self.first_slot_mirror
            .forget_after_consumption(&request.playlist_name, &initial.snapshot);
        self.spawn_remote_next_queue_fill(client_id.to_string());
        Ok(response)
    }

    pub(super) async fn handle_boundary(
        &self,
        client_id: &str,
        request: RemoteSessionNextRequest,
    ) -> RemoteResult<RemotePlaybackResponse> {
        self.ensure_code(&request.code)?;
        let snapshot = self.media.snapshot(client_id)?;
        let target = snapshot
            .entries
            .iter()
            .find(|entry| entry.id == request.entry_id)
            .map(|entry| entry.track.clone())
            .ok_or_else(|| RemoteShareError::not_found("remote media timeline entry not found"))?;
        let (response, refill) = {
            let mut sessions = self.lock_sessions()?;
            let session = sessions
                .by_client
                .get_mut(client_id)
                .ok_or_else(|| RemoteShareError::not_found("remote client session not found"))?;
            if self.media.snapshot(client_id)?.epoch != snapshot.epoch {
                return Err(RemoteShareError::unavailable("boundary superseded"));
            }
            let advanced = session.commit_boundary(&request.entry_id, &target)?;
            self.media.advance(client_id, &request.entry_id);
            (
                RemotePlaybackResponse {
                    session: session.view(),
                    timeline: snapshot.into(),
                },
                advanced,
            )
        };
        if refill {
            self.spawn_remote_next_queue_fill(client_id.to_owned());
        }
        Ok(response)
    }

    pub(super) async fn handle_stop(
        &self,
        client_id: &str,
        request: RemoteSessionCommandRequest,
    ) -> RemoteResult<RemotePlaybackResponse> {
        self.ensure_code(&request.code)?;
        let _order = self.command(client_id, request.order).await?;
        let view = {
            let mut sessions = self.lock_sessions()?;
            let session = sessions.by_client.entry(client_id.to_string()).or_default();
            session.current = None;
            session.current_entry_id = None;
            session.queue.clear();
            session.recently_played.clear();
            session.reset_symbolic_session()?;
            session.queue_fill_in_progress = false;
            session.prefetch_target_tracks = REMOTE_PREFETCH_MIN_FUTURE_TRACKS;
            session.state = RemotePlaybackState::Ready;
            session.view()
        };
        let timeline = self.media.prepare(client_id)?;
        Ok(RemotePlaybackResponse {
            session: view,
            timeline: timeline.into(),
        })
    }

    pub(super) fn apply_prefetch_reserve(
        &self,
        client_id: &str,
        revision: u32,
        target_tracks: usize,
    ) -> RemoteResult<()> {
        {
            let mut sessions = self.lock_sessions()?;
            if let Some(session) = sessions.by_client.get_mut(client_id) {
                if !session.set_prefetch_target(revision, target_tracks) {
                    return Ok(());
                }
            }
        }

        self.spawn_remote_next_queue_fill(client_id.to_owned());
        Ok(())
    }

    fn spawn_remote_next_queue_fill(&self, client_id: String) {
        let Ok(epoch) = self.media.snapshot(&client_id).map(|t| t.epoch) else {
            return;
        };
        let plan = {
            let Ok(mut sessions) = self.sessions.lock() else {
                return;
            };
            let Some(session) = sessions.by_client.get_mut(&client_id) else {
                return;
            };
            session.begin_queue_fill()
        };
        let Some(plan) = plan else {
            return;
        };
        let runtime = self.clone();
        tauri::async_runtime::spawn(async move {
            let current = plan.current.clone();
            let title = current.music_name.clone();
            let started = Instant::now();
            let proposed = propose_remote_queue_suffix(
                &runtime.app,
                &plan.symbolic_session,
                &current,
                &plan.existing_queue,
                &plan.recent_history,
                plan.target_tracks,
            )
            .await;
            let queue = match proposed {
                Ok(queue) => queue,
                Err(error) => {
                    runtime.finish_remote_queue_fill(&client_id, &current);
                    log::warn!(
                        target: REMOTE_SHARE_LOG_TARGET,
                        "remote_next_queue_fill_failed title=\"{}\" error=\"{}\" elapsed_ms={}",
                        escape_remote_log_value(&title),
                        escape_remote_log_value(&error.to_string()),
                        started.elapsed().as_millis()
                    );
                    sleep(Duration::from_secs(5)).await;
                    runtime.spawn_remote_next_queue_fill(client_id);
                    return;
                }
            };
            if !runtime
                .media
                .snapshot(&client_id)
                .is_ok_and(|s| s.epoch == epoch)
            {
                return;
            }
            let committed = match commit_remote_next_queue_for_current(
                &runtime.sessions,
                &client_id,
                &current,
                queue,
            ) {
                Ok(Some(committed)) => committed,
                Ok(None) => {
                    runtime.finish_remote_queue_fill(&client_id, &current);
                    log::info!(
                        target: REMOTE_SHARE_LOG_TARGET,
                        "remote_next_queue_fill_discarded title=\"{}\" reason=stale_session elapsed_ms={}",
                        escape_remote_log_value(&title),
                        started.elapsed().as_millis()
                    );
                    return;
                }
                Err(error) => {
                    runtime.finish_remote_queue_fill(&client_id, &current);
                    log::warn!(
                        target: REMOTE_SHARE_LOG_TARGET,
                        "remote_next_queue_fill_commit_failed title=\"{}\" error=\"{}\" elapsed_ms={}",
                        escape_remote_log_value(&title),
                        escape_remote_log_value(&error.message),
                        started.elapsed().as_millis()
                    );
                    return;
                }
            };
            let mut published = Vec::with_capacity(committed.len());
            for track in &committed {
                match remote_source(&runtime.app, track).await {
                    Ok(source) => published.push((track.clone(), source)),
                    Err(error) => {
                        rollback_remote_queue_append(
                            &runtime.sessions,
                            &client_id,
                            &current,
                            &committed,
                        );
                        runtime.finish_remote_queue_fill(&client_id, &current);
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_media_prefetch_source_failed title=\"{}\" error=\"{}\"",
                            escape_remote_log_value(&track.music_name),
                            escape_remote_log_value(&error.message)
                        );
                        sleep(Duration::from_secs(5)).await;
                        runtime.spawn_remote_next_queue_fill(client_id);
                        return;
                    }
                }
            }
            if !published.is_empty() {
                match runtime
                    .media
                    .append_tracks(&client_id, epoch, published)
                    .await
                {
                    Ok(Some(snapshot)) => {
                        if let Err(error) = runtime.send_timeline(&client_id, snapshot) {
                            log::warn!(
                                target: REMOTE_SHARE_LOG_TARGET,
                                "remote_media_timeline_projection_failed error=\"{}\"",
                                escape_remote_log_value(&error.message)
                            );
                        }
                    }
                    Ok(None) => {
                        rollback_remote_queue_append(
                            &runtime.sessions,
                            &client_id,
                            &current,
                            &committed,
                        );
                        runtime.finish_remote_queue_fill(&client_id, &current);
                        log::info!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_next_queue_fill_discarded title=\"{}\" reason=stale_timeline_session elapsed_ms={}",
                            escape_remote_log_value(&title),
                            started.elapsed().as_millis()
                        );
                        return;
                    }
                    Err(error) => {
                        rollback_remote_queue_append(
                            &runtime.sessions,
                            &client_id,
                            &current,
                            &committed,
                        );
                        runtime.finish_remote_queue_fill(&client_id, &current);
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_media_prefetch_failed error=\"{}\"",
                            escape_remote_log_value(&error.to_string())
                        );
                        sleep(Duration::from_secs(5)).await;
                        runtime.spawn_remote_next_queue_fill(client_id);
                        return;
                    }
                }
            }
            runtime.finish_remote_queue_fill(&client_id, &current);
            log::info!(
                target: REMOTE_SHARE_LOG_TARGET,
                "remote_next_queue_fill_finished title=\"{}\" committed={} target_tracks={} elapsed_ms={}",
                escape_remote_log_value(&title),
                committed.len(),
                plan.target_tracks,
                started.elapsed().as_millis()
            );
            if committed.is_empty() {
                sleep(Duration::from_secs(5)).await;
            }
            runtime.spawn_remote_next_queue_fill(client_id);
        });
    }

    fn finish_remote_queue_fill(&self, client_id: &str, current: &PlaybackTrack) {
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        let Some(session) = sessions.by_client.get_mut(client_id) else {
            return;
        };
        session.finish_queue_fill(current);
    }

    fn reset_to_ready(&self, client_id: &str) -> RemoteResult<()> {
        let mut sessions = self.lock_sessions()?;
        let session = sessions.by_client.entry(client_id.to_string()).or_default();
        session.current = None;
        session.current_entry_id = None;
        session.queue.clear();
        session.recently_played.clear();
        session.reset_symbolic_session()?;
        session.queue_fill_in_progress = false;
        session.state = RemotePlaybackState::Ready;
        Ok(())
    }

    fn commit_playback(
        &self,
        client_id: &str,
        playlist_name: String,
        current: PlaybackTrack,
        queue: Vec<PlaybackTrack>,
        timeline: Timeline,
    ) -> RemoteResult<RemotePlaybackResponse> {
        let current_entry_id = timeline.entries.first().map(|entry| entry.id.clone());
        let mut sessions = self.lock_sessions()?;
        let session = sessions.by_client.entry(client_id.to_string()).or_default();
        session.playlist_name = Some(playlist_name);
        session.current = Some(current.clone());
        session.current_entry_id = current_entry_id;
        session.queue = queue
            .into_iter()
            .filter(|track| !same_remote_track(track, &current))
            .collect();
        session.queue_fill_in_progress = false;
        observe_remote_recent_track(&mut session.recently_played, current.clone());
        session.state = RemotePlaybackState::Playing;
        Ok(RemotePlaybackResponse {
            session: session.view(),
            timeline: timeline.into(),
        })
    }
}

impl RemoteShareRuntime {
    fn send_timeline(&self, client_id: &str, snapshot: Timeline) -> RemoteResult<()> {
        let event = serde_json::json!({
            "kind": "session_playback_updated",
            "clientId": client_id,
            "timeline": RemoteTimeline::from(snapshot)
        });
        self.p2p_transport
            .send_relay_frame(event.to_string())
            .map_err(|e| RemoteShareError::unavailable(e.to_string()))
    }
}

pub(super) async fn remote_source(app: &AppHandle, track: &PlaybackTrack) -> RemoteResult<Source> {
    let metadata = tokio::fs::metadata(&track.file_path)
        .await
        .map_err(|_| RemoteShareError::not_found("audio file not found"))?;
    if metadata.len() == 0 {
        return Err(RemoteShareError::internal("empty audio file"));
    }
    let app = app.clone();
    let ffmpeg_path =
        task::spawn_blocking(move || ensure_managed_binary(&app, ManagedBinary::Ffmpeg))
            .await
            .map_err(|error| RemoteShareError::internal(error.to_string()))?
            .map_err(RemoteShareError::internal)?;
    Ok(Source {
        ffmpeg_path,
        file_path: track.file_path.clone(),
        start_ms: track.start_ms,
        end_ms: track.end_ms,
        gain_db: remote_audio_gain_db(track),
    })
}

pub(super) fn commit_remote_next_queue_for_current(
    sessions: &Arc<Mutex<RemoteShareSessions>>,
    client_id: &str,
    current: &PlaybackTrack,
    queue: Vec<PlaybackTrack>,
) -> RemoteResult<Option<Vec<PlaybackTrack>>> {
    let mut sessions = sessions
        .lock()
        .map_err(|_| RemoteShareError::internal("remote share sessions lock is poisoned"))?;
    let Some(session) = sessions.by_client.get_mut(client_id) else {
        return Ok(None);
    };
    if session.state != RemotePlaybackState::Playing
        || !session
            .current
            .as_ref()
            .is_some_and(|active| same_remote_track(active, current))
    {
        return Ok(None);
    }
    let queue = queue
        .into_iter()
        .filter(|track| !same_remote_track(track, current))
        .filter(|track| {
            !session
                .queue
                .iter()
                .any(|queued| same_remote_track(queued, track))
        })
        .collect::<Vec<_>>();
    session.queue.extend(queue.iter().cloned());
    Ok(Some(queue))
}

pub(super) fn rollback_remote_queue_append(
    sessions: &Arc<Mutex<RemoteShareSessions>>,
    client_id: &str,
    current: &PlaybackTrack,
    appended: &[PlaybackTrack],
) {
    let Ok(mut sessions) = sessions.lock() else {
        return;
    };
    let Some(session) = sessions.by_client.get_mut(client_id) else {
        return;
    };
    if !session
        .current
        .as_ref()
        .is_some_and(|active| same_remote_track(active, current))
    {
        return;
    }
    for expected in appended.iter().rev() {
        if session
            .queue
            .back()
            .is_some_and(|queued| same_remote_track(queued, expected))
        {
            session.queue.pop_back();
        } else {
            break;
        }
    }
}

impl RemoteShareSession {
    fn reset_symbolic_session(&mut self) -> RemoteResult<()> {
        let mut symbolic = self.symbolic_session.lock().map_err(|_| {
            RemoteShareError::internal("remote symbolic playback session lock is poisoned")
        })?;
        *symbolic = AudioStyleSymbolicPlaybackSession::default();
        Ok(())
    }

    pub(super) fn set_prefetch_target(&mut self, revision: u32, target_tracks: usize) -> bool {
        if revision <= self.prefetch_revision {
            return false;
        }
        self.prefetch_revision = revision;
        let target_tracks = target_tracks.clamp(
            REMOTE_PREFETCH_MIN_FUTURE_TRACKS,
            REMOTE_PREFETCH_MAX_FUTURE_TRACKS,
        );
        self.prefetch_target_tracks = target_tracks;
        true
    }

    pub(super) fn begin_queue_fill(&mut self) -> Option<RemoteQueueFillPlan> {
        if self.queue_fill_in_progress
            || self.state != RemotePlaybackState::Playing
            || self.queue.len() >= self.prefetch_target_tracks
        {
            return None;
        }
        let current = self.current.clone()?;
        self.queue_fill_in_progress = true;
        Some(RemoteQueueFillPlan {
            current,
            existing_queue: self.queue.iter().cloned().collect(),
            recent_history: self.recently_played.clone(),
            symbolic_session: Arc::clone(&self.symbolic_session),
            target_tracks: self.prefetch_target_tracks,
        })
    }

    pub(super) fn finish_queue_fill(&mut self, current: &PlaybackTrack) {
        if self
            .current
            .as_ref()
            .is_some_and(|active| same_remote_track(active, current))
        {
            self.queue_fill_in_progress = false;
        }
    }

    pub(super) fn commit_boundary(
        &mut self,
        entry_id: &str,
        target: &PlaybackTrack,
    ) -> RemoteResult<bool> {
        if self.current_entry_id.as_deref() == Some(entry_id) {
            return Ok(false);
        }
        let Some(next) = self.queue.pop_front() else {
            return Err(RemoteShareError::unavailable(
                "remote recommendation queue is empty at media boundary",
            ));
        };
        if !same_remote_track(&next, target) {
            self.queue.push_front(next);
            return Err(RemoteShareError::unavailable(
                "remote media boundary does not match the recommendation frontier",
            ));
        }
        self.playlist_name = Some(target.playlist_name.clone());
        self.current = Some(target.clone());
        self.current_entry_id = Some(entry_id.to_owned());
        self.queue_fill_in_progress = false;
        observe_remote_recent_track(&mut self.recently_played, target.clone());
        Ok(true)
    }

    pub(super) fn view(&self) -> RemoteSessionView {
        RemoteSessionView {
            state: self.state,
            playlist_name: self.playlist_name.clone(),
            current: self.current.as_ref().map(RemoteTrackView::from_track),
            queue_count: self.queue.len(),
        }
    }
}

impl RemoteTrackView {
    pub(super) fn from_track(track: &PlaybackTrack) -> Self {
        Self {
            playlist_name: track.playlist_name.clone(),
            title: track.music_name.clone(),
            start_ms: track.start_ms,
            end_ms: track.end_ms,
            duration_ms: track.end_ms.saturating_sub(track.start_ms),
        }
    }
}

fn observe_remote_recent_track(history: &mut Vec<PlaybackTrack>, track: PlaybackTrack) {
    #[cfg(not(test))]
    let changed = history
        .last()
        .is_none_or(|recorded| !same_remote_track(recorded, &track));
    history.retain(|item| !same_remote_track(item, &track));
    history.push(track.clone());
    #[cfg(not(test))]
    if changed {
        observe_playlist_playback_temporal_memory(&track);
    }
    const MAX_RECENT_HISTORY: usize = 48;
    if history.len() > MAX_RECENT_HISTORY {
        let excess = history.len() - MAX_RECENT_HISTORY;
        history.drain(0..excess);
    }
}

fn same_remote_track(left: &PlaybackTrack, right: &PlaybackTrack) -> bool {
    left.canonical_music_id == right.canonical_music_id
        || (left.music_url == right.music_url
            && left.start_ms == right.start_ms
            && left.end_ms == right.end_ms)
}

pub(super) fn remote_audio_gain_db(track: &PlaybackTrack) -> f32 {
    track
        .loudness_profile
        .as_ref()
        .and_then(playback_loudness_plan_for_profile)
        .map(|plan| plan.final_gain_db)
        .unwrap_or(0.0)
}
