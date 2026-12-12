use super::*;
#[derive(Clone)]
struct RemoteFirstSlotCargo {
    pub(super) snapshot: playable_index::PlaylistPlayableIndexSnapshot,
    pub(super) asset: Prepared,
}

fn remote_first_slot_snapshot_matches(
    expected: &playable_index::PlaylistPlayableIndexSnapshot,
    current: &playable_index::PlaylistPlayableIndexSnapshot,
) -> bool {
    let track_matches = expected
        .track
        .as_ref()
        .zip(current.track.as_ref())
        .is_some_and(|(expected, current)| {
            expected.playlist_name == current.playlist_name
                && expected.music_name == current.music_name
                && expected.canonical_music_id == current.canonical_music_id
                && expected.music_url == current.music_url
                && expected.file_path == current.file_path
                && expected.start_ms == current.start_ms
                && expected.end_ms == current.end_ms
                && expected.liked == current.liked
                && remote_audio_gain_db(expected).to_bits()
                    == remote_audio_gain_db(current).to_bits()
        });
    expected.is_same_credential(current) && track_matches
}

#[derive(Default)]
struct RemoteFirstSlotMirrorState {
    entries: HashMap<String, RemoteFirstSlotCargo>,
    refreshing: std::collections::HashSet<String>,
    pending: std::collections::HashSet<String>,
    epoch: u64,
}

#[derive(Clone)]
pub(super) struct RemoteFirstSlotMirror {
    app: AppHandle,
    media: Arc<MediaStore>,
    state: Arc<Mutex<RemoteFirstSlotMirrorState>>,
    preparation_permit: Arc<Semaphore>,
}

impl RemoteFirstSlotMirror {
    pub(super) fn new(app: AppHandle, media: Arc<MediaStore>) -> Self {
        Self {
            app,
            media,
            state: Arc::new(Mutex::new(RemoteFirstSlotMirrorState::default())),
            preparation_permit: Arc::new(Semaphore::new(REMOTE_FIRST_SLOT_PREPARATION_CONCURRENCY)),
        }
    }

    pub(super) fn clear(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.epoch = state.epoch.saturating_add(1);
            state.entries.clear();
            state.refreshing.clear();
            state.pending.clear();
        }
    }

    pub(super) async fn prepared_for_start(
        &self,
        playlist_name: &str,
        snapshot: &playable_index::PlaylistPlayableIndexSnapshot,
    ) -> RemoteResult<Prepared> {
        let warm = self
            .state
            .lock()
            .map_err(|_| RemoteShareError::internal("first-slot lock poisoned"))?
            .entries
            .get(playlist_name)
            .filter(|cargo| remote_first_slot_snapshot_matches(&cargo.snapshot, snapshot))
            .map(|cargo| cargo.asset.clone());
        let track = snapshot
            .track
            .as_ref()
            .ok_or_else(|| RemoteShareError::unavailable("first slot is empty"))?;
        if let Some(asset) = warm {
            if self
                .media
                .prepared_asset_matches_source(
                    &asset,
                    &track.file_path,
                    track.start_ms,
                    track.end_ms,
                    remote_audio_gain_db(track),
                )
                .await?
            {
                return Ok(asset);
            }
        }
        // Cold start and a changed file both need just the first fragment.
        let source = remote_source(&self.app, track).await?;
        Ok(self.media.prepare_source(source).await?)
    }

    pub(super) fn forget_after_consumption(
        &self,
        playlist_name: &str,
        snapshot: &playable_index::PlaylistPlayableIndexSnapshot,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state
            .entries
            .get(playlist_name)
            .is_some_and(|cargo| cargo.snapshot.is_same_credential(snapshot))
        {
            state.entries.remove(playlist_name);
        }
    }

    #[cfg(not(test))]
    fn refresh_epoch_is_current(&self, epoch: u64) -> bool {
        self.state.lock().is_ok_and(|state| state.epoch == epoch)
    }

    #[cfg(not(test))]
    fn refresh_attempt_is_current(
        &self,
        playlist_name: &str,
        epoch: u64,
        snapshot: &playable_index::PlaylistPlayableIndexSnapshot,
    ) -> Result<bool> {
        if !self.refresh_epoch_is_current(epoch) {
            return Ok(false);
        }
        let current = playable_index::read_playlist_source(playlist_name)?;
        Ok(current
            .as_ref()
            .is_some_and(|current| remote_first_slot_snapshot_matches(snapshot, current)))
    }

    #[cfg(not(test))]
    fn begin_refresh_attempt(&self, playlist_name: &str, epoch: u64) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.epoch != epoch || !state.refreshing.contains(playlist_name) {
            return false;
        }
        state.pending.remove(playlist_name);
        true
    }

    #[cfg(not(test))]
    pub(super) fn refresh_all(&self) {
        let snapshots = match playable_index::read_first_slot_sources() {
            Ok(snapshots) => snapshots,
            Err(error) => {
                log::warn!(
                    target: REMOTE_SHARE_LOG_TARGET,
                    "remote_first_slot_mirror_catch_up_failed error=\"{}\"",
                    escape_remote_log_value(&error.to_string())
                );
                return;
            }
        };
        let names = snapshots
            .iter()
            .map(|snapshot| snapshot.playlist_name.as_str())
            .collect::<std::collections::HashSet<_>>();
        if let Ok(mut state) = self.state.lock() {
            state
                .entries
                .retain(|name, _| names.contains(name.as_str()));
        }
        for snapshot in snapshots {
            self.refresh_playlist(snapshot.playlist_name);
        }
    }

    #[cfg(not(test))]
    pub(super) fn refresh_playlist(&self, playlist_name: String) {
        let epoch = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if !state.refreshing.insert(playlist_name.clone()) {
                state.pending.insert(playlist_name);
                return;
            }
            state.epoch
        };
        let mirror = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let snapshot = match playable_index::read_playlist_source(&playlist_name) {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_first_slot_mirror_read_failed playlist=\"{}\" error=\"{}\"",
                            escape_remote_log_value(&playlist_name),
                            escape_remote_log_value(&error.to_string())
                        );
                        None
                    }
                };
                let Some(snapshot) = snapshot else {
                    mirror.remove_if_epoch(&playlist_name, epoch, None);
                    if !mirror.finish_refresh(&playlist_name, epoch) {
                        break;
                    }
                    continue;
                };
                let Some(track) = snapshot.track.clone() else {
                    mirror.remove_if_epoch(&playlist_name, epoch, Some(&snapshot));
                    if !mirror.finish_refresh(&playlist_name, epoch) {
                        break;
                    }
                    continue;
                };
                if !mirror.refresh_epoch_is_current(epoch) {
                    break;
                }
                match mirror.refresh_attempt_is_current(&playlist_name, epoch, &snapshot) {
                    Ok(true) => {}
                    Ok(false) => {
                        if !mirror.refresh_epoch_is_current(epoch) {
                            break;
                        }
                        continue;
                    }
                    Err(error) => {
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_first_slot_mirror_current_read_failed playlist=\"{}\" error=\"{}\"",
                            escape_remote_log_value(&playlist_name),
                            escape_remote_log_value(&error.to_string())
                        );
                        sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
                        continue;
                    }
                }
                if !mirror.begin_refresh_attempt(&playlist_name, epoch) {
                    break;
                }
                let permit = match Arc::clone(&mirror.preparation_permit).acquire_owned().await {
                    Ok(permit) => permit,
                    Err(_) => break,
                };
                match mirror.refresh_attempt_is_current(&playlist_name, epoch, &snapshot) {
                    Ok(true) => {}
                    Ok(false) => {
                        drop(permit);
                        if !mirror.refresh_epoch_is_current(epoch) {
                            break;
                        }
                        continue;
                    }
                    Err(error) => {
                        drop(permit);
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_first_slot_mirror_current_read_failed_after_permit playlist=\"{}\" error=\"{}\"",
                            escape_remote_log_value(&playlist_name),
                            escape_remote_log_value(&error.to_string())
                        );
                        sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
                        continue;
                    }
                }
                let prepared = async {
                    let _permit = permit;
                    let source = remote_source(&mirror.app, &track).await?;
                    mirror
                        .media
                        .prepare_source(source)
                        .await
                        .map_err(|error| RemoteShareError::unavailable(error.to_string()))
                }
                .await;
                match prepared {
                    Ok(asset) => {
                        let current = playable_index::read_playlist_source(&playlist_name)
                            .ok()
                            .flatten();
                        let current_matches = current.as_ref().is_some_and(|current| {
                            remote_first_slot_snapshot_matches(&snapshot, current)
                        });
                        let Ok(mut state) = mirror.state.lock() else {
                            break;
                        };
                        if state.epoch != epoch {
                            break;
                        }
                        if current_matches {
                            state.entries.insert(
                                playlist_name.clone(),
                                RemoteFirstSlotCargo {
                                    snapshot: snapshot.clone(),
                                    asset,
                                },
                            );
                            log::info!(
                                target: REMOTE_SHARE_LOG_TARGET,
                                "remote_first_slot_mirror_ready playlist=\"{}\" generation={} credential_id=present",
                                escape_remote_log_value(&playlist_name),
                                snapshot.generation
                            );
                        } else {
                            state.entries.remove(&playlist_name);
                            log::info!(
                                target: REMOTE_SHARE_LOG_TARGET,
                                "remote_first_slot_mirror_stale playlist=\"{}\" generation={}",
                                escape_remote_log_value(&playlist_name),
                                snapshot.generation
                            );
                            continue;
                        }
                    }
                    Err(error) => {
                        mirror.remove_if_epoch(&playlist_name, epoch, Some(&snapshot));
                        log::warn!(
                            target: REMOTE_SHARE_LOG_TARGET,
                            "remote_first_slot_mirror_prepare_failed playlist=\"{}\" generation={} error=\"{}\"",
                            escape_remote_log_value(&playlist_name),
                            snapshot.generation,
                            escape_remote_log_value(&error.message)
                        );
                        if !mirror.refresh_epoch_is_current(epoch) {
                            break;
                        }
                        match playable_index::read_playlist_source(&playlist_name) {
                            Ok(Some(current))
                                if remote_first_slot_snapshot_matches(&snapshot, &current) =>
                            {
                                sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
                            }
                            Ok(_) => {}
                            Err(read_error) => {
                                log::warn!(
                                    target: REMOTE_SHARE_LOG_TARGET,
                                    "remote_first_slot_mirror_retry_read_failed playlist=\"{}\" error=\"{}\"",
                                    escape_remote_log_value(&playlist_name),
                                    escape_remote_log_value(&read_error.to_string())
                                );
                                sleep(REMOTE_RELAY_RECONNECT_DELAY).await;
                            }
                        }
                        continue;
                    }
                }
                if !mirror.finish_refresh(&playlist_name, epoch) {
                    break;
                }
            }
        });
    }

    #[cfg(not(test))]
    fn remove_if_epoch(
        &self,
        playlist_name: &str,
        epoch: u64,
        snapshot: Option<&playable_index::PlaylistPlayableIndexSnapshot>,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.epoch != epoch {
            return;
        }
        let should_remove = state.entries.get(playlist_name).is_some_and(|cargo| {
            snapshot.is_none_or(|snapshot| cargo.snapshot.is_same_credential(snapshot))
        });
        if should_remove {
            state.entries.remove(playlist_name);
        }
    }

    #[cfg(not(test))]
    fn finish_refresh(&self, playlist_name: &str, epoch: u64) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.epoch != epoch {
            return false;
        }
        if state.pending.remove(playlist_name) {
            return true;
        }
        state.refreshing.remove(playlist_name);
        false
    }

    #[cfg(test)]
    pub(super) fn refresh_all(&self) {}

    #[cfg(test)]
    pub(super) fn refresh_playlist(&self, _playlist_name: String) {}
}
