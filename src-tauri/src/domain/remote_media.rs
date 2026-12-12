use super::media_wire::{MAX_DATA, PAYLOAD, RATES, SEGMENT_MS, Segment};
use super::player::model::PlaybackTrack;
use crate::utils::binaries::{ManagedBinary, acquire_managed_binary_usage};
use anyhow::{Result, anyhow, ensure};
use bytes::{Bytes, BytesMut};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{Semaphore, watch},
    time::timeout,
};

const CACHE_BYTES: usize = 16 * 1024 * 1024;
const AHEAD: u32 = 8;

#[derive(Clone)]
pub(super) struct Source {
    pub ffmpeg_path: PathBuf,
    pub file_path: PathBuf,
    pub start_ms: u32,
    pub end_ms: u32,
    pub gain_db: f32,
}
#[derive(Clone)]
pub(super) struct Prepared {
    source: Arc<Source>,
    modified: SystemTime,
    key: u64,
}
#[derive(Clone)]
pub(super) struct Entry {
    pub id: String,
    pub track: PlaybackTrack,
    pub index: u32,
}
pub(super) struct Timeline {
    pub epoch: u64,
    pub entries: Vec<Entry>,
}
struct Publication {
    epoch: u64,
    tracks: VecDeque<(Entry, Prepared)>,
}
impl Publication {
    fn snapshot(&self) -> Timeline {
        Timeline {
            epoch: self.epoch,
            entries: self.tracks.iter().map(|(entry, _)| entry.clone()).collect(),
        }
    }
    fn push(&mut self, track: PlaybackTrack, prepared: Prepared) {
        let index = self.tracks.back().map_or(0, |(last, _)| last.index + 1);
        self.tracks.push_back((
            Entry {
                id: format!("{}-{index}", self.epoch),
                track,
                index,
            },
            prepared,
        ));
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) struct Key(u64, u32, u32);
#[derive(Default)]
struct Cache {
    bytes: usize,
    parts: HashMap<Key, (Bytes, Bytes)>,
    fifo: VecDeque<Key>,
    running: HashMap<Key, watch::Receiver<bool>>,
}
impl Cache {
    fn put(&mut self, key: Key, init: Bytes, part: Bytes) {
        if self.parts.contains_key(&key) {
            return;
        }
        self.bytes += init.len() + part.len();
        self.fifo.push_back(key);
        self.parts.insert(key, (init, part));
        while self.bytes > CACHE_BYTES {
            let (init, part) = self.parts.remove(&self.fifo.pop_front().unwrap()).unwrap();
            self.bytes -= init.len() + part.len();
        }
    }
    fn get(&self, key: Key, init: bool) -> Option<Bytes> {
        let (header, part) = self.parts.get(&key)?;
        if !init {
            return Some(part.clone());
        }
        let mut body = BytesMut::with_capacity(header.len() + part.len());
        body.extend_from_slice(header);
        body.extend_from_slice(part);
        Some(body.freeze())
    }
}

pub(super) struct MediaStore {
    sessions: Mutex<HashMap<String, Publication>>,
    clock: AtomicU64,
    cache: Mutex<Cache>,
    encoders: Semaphore,
}

impl MediaStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::default(),
            clock: AtomicU64::new(1),
            cache: Mutex::default(),
            encoders: Semaphore::new(4),
        })
    }
    pub fn clear(&self) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear()
    }
    pub fn remove(&self, id: &str) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }
    pub fn prepare(&self, id: &str) -> Result<Timeline> {
        let epoch = self.clock.fetch_add(1, Ordering::Relaxed);
        let publication = Publication {
            epoch,
            tracks: VecDeque::new(),
        };
        let snapshot = publication.snapshot();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), publication);
        Ok(snapshot)
    }
    pub fn snapshot(&self, id: &str) -> Result<Timeline> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(Publication::snapshot)
            .ok_or_else(|| anyhow!("unknown session"))
    }
    pub fn advance(&self, id: &str, entry_id: &str) {
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(id)
        {
            if let Some(index) = session.tracks.iter().position(|(e, _)| e.id == entry_id) {
                session.tracks.drain(..index);
            }
        }
    }
    pub fn publish_start(
        &self,
        id: &str,
        epoch: u64,
        track: PlaybackTrack,
        prepared: Prepared,
    ) -> Result<Timeline> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let session = sessions
            .get_mut(id)
            .filter(|s| s.epoch == epoch && s.tracks.is_empty())
            .ok_or_else(|| anyhow!("start superseded"))?;
        session.push(track, prepared);
        Ok(session.snapshot())
    }
    pub async fn append_tracks(
        self: &Arc<Self>,
        id: &str,
        epoch: u64,
        tracks: Vec<(PlaybackTrack, Source)>,
    ) -> Result<Option<Timeline>> {
        let mut items = Vec::new();
        for (track, source) in tracks {
            items.push((track, self.prepare_source(source).await?))
        }
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = sessions
            .get_mut(id)
            .filter(|s| s.epoch == epoch && !s.tracks.is_empty())
        else {
            return Ok(None);
        };
        for (track, p) in items {
            session.push(track, p)
        }
        Ok(Some(session.snapshot()))
    }
    pub async fn prepared_asset_matches_source(
        &self,
        p: &Prepared,
        path: &Path,
        start: u32,
        end: u32,
        gain: f32,
    ) -> Result<bool> {
        let s = &p.source;
        Ok(s.file_path == path
            && s.start_ms == start
            && s.end_ms == end
            && s.gain_db.to_bits() == gain.to_bits()
            && tokio::fs::metadata(path).await?.modified()? == p.modified)
    }
    pub async fn prepare_source(self: &Arc<Self>, source: Source) -> Result<Prepared> {
        ensure!(source.end_ms > source.start_ms, "empty clip");
        let prepared = Prepared {
            modified: tokio::fs::metadata(&source.file_path).await?.modified()?,
            source: Arc::new(source),
            key: self.clock.fetch_add(1, Ordering::Relaxed),
        };
        self.load(&prepared, 0, RATES[0], false, 1).await?;
        Ok(prepared)
    }
    pub fn cached(&self, key: Key, init: bool) -> Option<Bytes> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key, init)
    }
    pub async fn fetch(self: &Arc<Self>, client: &str, s: Segment) -> Result<(Key, Bytes)> {
        ensure!(RATES.contains(&s.rate), "invalid bitrate");
        let p = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(client)
            .filter(|session| session.epoch == s.epoch)
            .and_then(|session| session.tracks.iter().find(|(e, _)| e.index == s.track))
            .map(|(_, p)| p.clone())
            .ok_or_else(|| anyhow!("stale track"))?;
        self.load(&p, s.seg, s.rate, s.init, AHEAD).await
    }
    async fn load(
        self: &Arc<Self>,
        p: &Prepared,
        seg: u32,
        rate: u32,
        init: bool,
        count: u32,
    ) -> Result<(Key, Bytes)> {
        let total = (p.source.end_ms - p.source.start_ms).div_ceil(SEGMENT_MS);
        ensure!(seg < total, "invalid segment");
        let key = Key(p.key, seg, rate);
        let mut ready = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = cache.get(key, init) {
                return Ok((key, bytes));
            }
            if !cache.running.contains_key(&key) {
                let end = total.min(seg + count);
                let mut jobs = Vec::new();
                for index in seg..end {
                    let k = Key(p.key, index, rate);
                    if cache.running.contains_key(&k) || cache.parts.contains_key(&k) {
                        break;
                    }
                    let (tx, rx) = watch::channel(false);
                    cache.running.insert(k, rx);
                    jobs.push((k, tx));
                }
                let store = self.clone();
                let source = p.source.clone();
                tokio::spawn(async move {
                    let _permit = store.encoders.acquire().await.unwrap();
                    let work = encode(
                        &source,
                        seg,
                        rate,
                        jobs.len() as u32,
                        |offset, header, part| {
                            let (k, tx) = &jobs[offset];
                            store
                                .cache
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .put(*k, header, part);
                            tx.send_replace(true);
                        },
                    );
                    if !matches!(timeout(Duration::from_secs(30), work).await, Ok(Ok(()))) {
                        log::warn!("remote AAC encoder stopped before end of window");
                    }
                    let mut cache = store.cache.lock().unwrap_or_else(|e| e.into_inner());
                    for (k, _) in jobs {
                        cache.running.remove(&k);
                    }
                });
            }
            cache.running[&key].clone()
        };
        ready
            .wait_for(|done| *done)
            .await
            .map_err(|_| anyhow!("encoding failed"))?;
        Ok((
            key,
            self.cached(key, init)
                .ok_or_else(|| anyhow!("evicted fragment"))?,
        ))
    }
}

async fn read_box(
    input: &mut (impl AsyncRead + Unpin),
    tag: &[u8; 4],
    out: &mut BytesMut,
) -> Result<()> {
    let mut header = [0; 8];
    input.read_exact(&mut header).await?;
    let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
    ensure!(
        &header[4..] == tag && (8..=MAX_DATA * PAYLOAD - out.len()).contains(&len),
        "invalid fMP4 box"
    );
    let start = out.len();
    out.extend_from_slice(&header);
    out.resize(start + len, 0);
    input.read_exact(&mut out[start + 8..]).await?;
    Ok(())
}

async fn encode(
    s: &Source,
    seg: u32,
    rate: u32,
    count: u32,
    mut emit: impl FnMut(usize, Bytes, Bytes),
) -> Result<()> {
    // All rungs use integral AAC frame counts per segment (48, 64 or 96).
    let hz = match rate {
        64 => 24000,
        96 => 32000,
        _ => 48000,
    };
    let start = s.start_ms + seg * SEGMENT_MS;
    let duration = (s.end_ms - start).min(count * SEGMENT_MS);
    // A container may advertise a few more samples than the decoder yields.
    // Pad only the final window, including a seek past the last decoded sample.
    let mut filter = format!("volume={}dB", s.gain_db);
    if duration == s.end_ms - start {
        filter.push_str(&format!(",apad=whole_dur={duration}ms"));
    }
    let _usage = acquire_managed_binary_usage(ManagedBinary::Ffmpeg, "remote-media");
    let mut cmd = Command::new(&s.ffmpeg_path);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let mut child = cmd
        .kill_on_drop(true)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-ss",
            &format!("{start}ms"),
            "-i",
        ])
        .arg(&s.file_path)
        .args([
            "-t",
            &format!("{duration}ms"),
            "-map",
            "0:a:0",
            "-vn",
            "-map_metadata",
            "-1",
            "-af",
            &filter,
            "-ac",
            "2",
            "-ar",
            &hz.to_string(),
            "-c:a",
            "aac",
            "-profile:a",
            "aac_low",
            "-b:a",
            &format!("{rate}k"),
            "-bsf:a",
            "noise=drop='eq(n,0)'",
            "-frag_duration",
            &(SEGMENT_MS * 1000).to_string(),
            "-movflags",
            "+empty_moov+default_base_moof+skip_trailer",
            "-flush_packets",
            "1",
            "-f",
            "mp4",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdout.take().unwrap();
    let mut header = BytesMut::new();
    read_box(&mut pipe, b"ftyp", &mut header).await?;
    read_box(&mut pipe, b"moov", &mut header).await?;
    let header = header.freeze();
    for i in 0..count {
        let mut part = BytesMut::new();
        read_box(&mut pipe, b"moof", &mut part).await?;
        read_box(&mut pipe, b"mdat", &mut part).await?;
        ensure!(
            header.len() + part.len() <= MAX_DATA * PAYLOAD,
            "oversized fragment"
        );
        emit(i as usize, header.clone(), part.freeze());
    }
    drop(pipe);
    ensure!(child.wait().await?.success(), "AAC encoding failed");
    Ok(())
}

#[cfg(test)]
#[path = "remote_media.test.rs"]
mod tests;
