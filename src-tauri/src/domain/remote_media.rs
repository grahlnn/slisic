use super::media_wire::{FragmentError, MAX_DATA, PAYLOAD, RATES, SEGMENT_MS, Segment};
use super::player::model::PlaybackTrack;
use crate::utils::binaries::{ManagedBinary, acquire_managed_binary_usage};
use anyhow::{Result, anyhow, ensure};
use bytes::{Bytes, BytesMut};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{Semaphore, oneshot, watch},
    time::timeout,
};

const CACHE_BYTES: usize = 16 * 1024 * 1024;
const ENCODERS: usize = 3;
const ENCODE_TIMEOUT: Duration = Duration::from_secs(30);
const HZ: u32 = 48_000;
const SEGMENT_SAMPLES: u64 = (HZ as u64 * SEGMENT_MS as u64) / 1000;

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
    pub gain_db: f32,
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
                gain_db: prepared.source.gain_db,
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
    streams: HashMap<(u64, u32), Stream>,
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

#[derive(Clone, Copy)]
struct Demand {
    end: u32,
    retire: bool,
}

struct Stream {
    origin: u32,
    demand: watch::Sender<Demand>,
    ready: watch::Receiver<u32>,
    touched: u64,
    active: bool,
    _cancel: oneshot::Sender<()>,
}
impl Stream {
    fn idle(&self) -> bool {
        *self.ready.borrow() >= self.demand.borrow().end
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Consumer {
    Prewarm,
    Shared,
    Exclusive,
}

enum Fragment {
    Cached(Bytes),
    Pending(watch::Receiver<u32>),
}

pub(super) struct MediaStore {
    sessions: Mutex<HashMap<String, Publication>>,
    clock: AtomicU64,
    cache: Mutex<Cache>,
    encoders: Arc<Semaphore>,
}

impl MediaStore {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sessions: Mutex::default(),
            clock: AtomicU64::new(1),
            cache: Mutex::default(),
            encoders: Arc::new(Semaphore::new(ENCODERS)),
        })
    }
    pub fn clear(&self) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.clear();
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .streams
            .clear();
    }
    pub fn remove(&self, id: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = sessions.remove(id) {
            self.retire(&sessions, old.tracks.into_iter().map(|(_, p)| p.key));
        }
    }
    pub fn prepare(&self, id: &str) -> Result<Timeline> {
        let epoch = self.clock.fetch_add(1, Ordering::Relaxed);
        let publication = Publication {
            epoch,
            tracks: VecDeque::new(),
        };
        let snapshot = publication.snapshot();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = sessions.insert(id.to_owned(), publication) {
            self.retire(&sessions, old.tracks.into_iter().map(|(_, p)| p.key));
        }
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
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = sessions.get_mut(id) else {
            return;
        };
        if let Some(index) = session.tracks.iter().position(|(e, _)| e.id == entry_id) {
            let old = session.tracks.drain(..index).collect::<Vec<_>>();
            self.retire(&sessions, old.into_iter().map(|(_, p)| p.key));
        }
    }
    fn retire(&self, sessions: &HashMap<String, Publication>, old: impl IntoIterator<Item = u64>) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        for asset in old {
            if !sessions
                .values()
                .any(|s| s.tracks.iter().any(|(_, p)| p.key == asset))
            {
                cache.streams.retain(|(key, _), _| *key != asset);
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
        let Some(session) = sessions
            .get_mut(id)
            .filter(|s| s.epoch == epoch && s.tracks.is_empty())
        else {
            self.retire(&sessions, [prepared.key]);
            return Err(anyhow!("start superseded"));
        };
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
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache
                .streams
                .retain(|(key, _), _| !items.iter().any(|(_, p)| p.key == *key));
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
        let key = Key(prepared.key, 0, RATES[0]);
        if let Some(part) = self.request(&prepared, key, false, Consumer::Prewarm)? {
            self.wait(key, false, part).await?;
        }
        Ok(prepared)
    }
    pub fn cached(&self, key: Key, init: bool) -> Option<Bytes> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key, init)
    }
    pub async fn fetch(
        self: &Arc<Self>,
        client: &str,
        s: Segment,
    ) -> std::result::Result<(Key, Bytes), FragmentError> {
        if !RATES.contains(&s.rate) {
            return Err(FragmentError::InvalidSegment);
        }
        let (key, part) = {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let (_, p) = sessions
                .get(client)
                .filter(|session| session.epoch == s.epoch)
                .and_then(|session| session.tracks.iter().find(|(e, _)| e.index == s.track))
                .ok_or(FragmentError::Stale)?;
            if s.seg >= p.source.segments() {
                return Err(FragmentError::InvalidSegment);
            }
            let key = Key(p.key, s.seg, s.rate);
            let shared = sessions
                .values()
                .filter(|session| session.tracks.iter().any(|(_, asset)| asset.key == p.key))
                .nth(1)
                .is_some();
            let consumer = if shared {
                Consumer::Shared
            } else {
                Consumer::Exclusive
            };
            let part = self
                .request(p, key, s.init, consumer)
                .map_err(|_| FragmentError::EncodeError)?
                .ok_or(FragmentError::Busy)?;
            (key, part)
        };
        self.wait(key, s.init, part).await.map(|body| (key, body)).map_err(|error| {
            tracing::warn!(asset = key.0, track = s.track, seg = s.seg, rate = s.rate, %error, "remote AAC fetch failed");
            FragmentError::EncodeError
        })
    }
    fn request(
        self: &Arc<Self>,
        p: &Prepared,
        key: Key,
        init: bool,
        consumer: Consumer,
    ) -> Result<Option<Fragment>> {
        let active = consumer != Consumer::Prewarm;
        let Key(asset, seg, rate) = key;
        let total = p.source.segments();
        ensure!(seg < total, "invalid segment");
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let touched = self.clock.fetch_add(1, Ordering::Relaxed);
        let stream_key = (asset, rate);
        cache.streams.retain(|_, stream| !stream.demand.is_closed());
        if let Some(bytes) = cache.get(key, init) {
            if let Some(stream) = cache.streams.get_mut(&stream_key) {
                stream.touched = touched;
                stream.active |= active;
            }
            return Ok(Some(Fragment::Cached(bytes)));
        }
        if let Some(stream) = cache.streams.get_mut(&stream_key) {
            let demand = *stream.demand.borrow();
            if seg >= stream.origin && seg >= *stream.ready.borrow() && !demand.retire {
                stream.touched = touched;
                stream.active |= active;
                stream.demand.send_if_modified(|demand| {
                    let grew = seg >= demand.end;
                    demand.end = demand.end.max(seg + 1);
                    grew
                });
                return Ok(Some(Fragment::Pending(stream.ready.clone())));
            }
        }
        cache.streams.remove(&stream_key);
        if consumer == Consumer::Exclusive {
            cache.streams.retain(|(id, _), stream| {
                if *id != asset {
                    return true;
                }
                if stream.idle() {
                    return false;
                }
                // Finish already-requested fragments of the departing tier before reaping it.
                stream.demand.send_modify(|demand| demand.retire = true);
                true
            });
        }
        if cache.streams.len() >= ENCODERS {
            let idle = cache
                .streams
                .iter()
                .filter(|(_, stream)| stream.idle() && (active || !stream.active))
                .min_by_key(|(_, stream)| (stream.active, stream.touched))
                .map(|(key, _)| *key);
            let Some(idle) = idle else { return Ok(None) };
            cache.streams.remove(&idle);
        }
        let (demand, requested) = watch::channel(Demand {
            end: seg + 1,
            retire: false,
        });
        let (progress, ready) = watch::channel(seg);
        let (cancel, stopped) = oneshot::channel();
        cache.streams.insert(
            stream_key,
            Stream {
                origin: seg,
                demand,
                ready: ready.clone(),
                touched,
                active,
                _cancel: cancel,
            },
        );
        let (store, source, encoders) = (
            Arc::downgrade(self),
            p.source.clone(),
            self.encoders.clone(),
        );
        tokio::spawn(async move {
            let mut stopped = stopped;
            let _permit = tokio::select! {
                biased;
                _ = &mut stopped => return,
                permit = encoders.acquire_owned() => permit.expect("encoder semaphore remains open"),
            };
            if let Err(error) =
                Self::encode_stream(store, &source, key, requested, progress, stopped).await
            {
                if let Some(time) = error.downcast_ref::<FragmentTimeMismatch>() {
                    tracing::warn!(asset, seg = time.seg, rate, origin = time.origin,
                        local_tfdt = time.local, expected_tfdt = time.expected, %error);
                } else {
                    tracing::warn!(asset, seg, rate, origin = seg.saturating_sub(1), %error, "remote AAC stream ended");
                }
            }
        });
        Ok(Some(Fragment::Pending(ready)))
    }
    async fn wait(&self, key: Key, init: bool, fragment: Fragment) -> Result<Bytes> {
        match fragment {
            Fragment::Cached(bytes) => Ok(bytes),
            Fragment::Pending(mut ready) => {
                ready
                    .wait_for(|next| *next > key.1)
                    .await
                    .map_err(|_| anyhow!("encoding stopped"))?;
                self.cached(key, init)
                    .ok_or_else(|| anyhow!("evicted fragment"))
            }
        }
    }
    async fn encode_stream(
        store: Weak<Self>,
        source: &Source,
        Key(asset, seg, rate): Key,
        mut requested: watch::Receiver<Demand>,
        progress: watch::Sender<u32>,
        mut stopped: oneshot::Receiver<()>,
    ) -> Result<()> {
        let mut encoder = Encoder::start(source, seg, rate)?;
        let run = async {
            timeout(ENCODE_TIMEOUT, encoder.read_init()).await??;
            for index in seg..source.segments() {
                let demand = *requested
                    .wait_for(|demand| demand.end > index || demand.retire)
                    .await?;
                if demand.end <= index {
                    encoder.terminate().await;
                    return Ok(());
                }
                let part = timeout(ENCODE_TIMEOUT, encoder.next(index)).await??;
                store
                    .upgrade()
                    .ok_or_else(|| anyhow!("media store closed"))?
                    .cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(Key(asset, index, rate), encoder.init.clone(), part);
                progress.send_replace(index + 1);
            }
            encoder.finish().await
        };
        let result = tokio::select! {
            biased;
            _ = &mut stopped => None,
            result = run => Some(result),
        };
        if !matches!(result, Some(Ok(()))) {
            encoder.terminate().await;
        }
        result.unwrap_or(Ok(()))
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

impl Source {
    fn segments(&self) -> u32 {
        (self.end_ms - self.start_ms).div_ceil(SEGMENT_MS)
    }
}

#[derive(Debug)]
struct FragmentTimeMismatch {
    seg: u32,
    origin: u32,
    local: u64,
    expected: u64,
}

impl std::fmt::Display for FragmentTimeMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "unexpected AAC fragment time: seg={} origin={} local_tfdt={} expected_tfdt={}",
            self.seg, self.origin, self.local, self.expected
        )
    }
}

struct Encoder {
    child: tokio::process::Child,
    pipe: tokio::process::ChildStdout,
    init: Bytes,
    origin: u32,
    discard: bool,
    _usage: crate::utils::binaries::ManagedBinaryUsageGuard,
}

impl Encoder {
    fn start(s: &Source, seg: u32, rate: u32) -> Result<Self> {
        // One full aligned fragment supplies the AAC encoder and resampler history.
        let origin = seg.saturating_sub(1);
        let start = s.start_ms + origin * SEGMENT_MS;
        let duration = s.end_ms - start;
        // After resampling, count decoded PCM samples before AAC framing.
        let filter = format!(
            "volume={}dB,aresample={HZ},asetpts=N/SR/TB,apad=whole_dur={duration}ms",
            s.gain_db
        );
        let usage = acquire_managed_binary_usage(ManagedBinary::Ffmpeg, "remote-media");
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
                &HZ.to_string(),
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
        let pipe = child.stdout.take().unwrap();
        Ok(Self {
            child,
            pipe,
            init: Bytes::new(),
            origin,
            discard: seg != origin,
            _usage: usage,
        })
    }
    async fn read_init(&mut self) -> Result<()> {
        let mut init = BytesMut::new();
        read_box(&mut self.pipe, b"ftyp", &mut init).await?;
        read_box(&mut self.pipe, b"moov", &mut init).await?;
        self.init = init.freeze();
        if self.discard {
            self.next(self.origin).await?;
        }
        Ok(())
    }
    async fn read_fragment(&mut self) -> Result<BytesMut> {
        let mut part = BytesMut::new();
        read_box(&mut self.pipe, b"moof", &mut part).await?;
        read_box(&mut self.pipe, b"mdat", &mut part).await?;
        ensure!(
            self.init.len() + part.len() <= MAX_DATA * PAYLOAD,
            "oversized fragment"
        );
        Ok(part)
    }
    async fn next(&mut self, index: u32) -> Result<Bytes> {
        let mut part = self.read_fragment().await?;
        let (at, local) = fragment_time(&part)?;
        let global = local + u64::from(self.origin) * SEGMENT_SAMPLES;
        let expected = u64::from(index - self.origin) * SEGMENT_SAMPLES;
        if local != expected {
            return Err(anyhow::Error::msg(FragmentTimeMismatch {
                seg: index,
                origin: self.origin,
                local,
                expected,
            }));
        }
        if global != local {
            part[at..at + 8].copy_from_slice(&global.to_be_bytes());
        }
        Ok(part.freeze())
    }
    async fn finish(&mut self) -> Result<()> {
        ensure!(
            timeout(ENCODE_TIMEOUT, self.child.wait()).await??.success(),
            "AAC encoding failed"
        );
        Ok(())
    }
    async fn terminate(&mut self) {
        let _ = self.child.kill().await;
    }
}

fn fragment_time(part: &[u8]) -> Result<(usize, u64)> {
    let tfdt = mp4_payload(mp4_payload(mp4_payload(part, b"moof")?, b"traf")?, b"tfdt")?;
    ensure!(tfdt.first() == Some(&1) && tfdt.len() >= 12, "invalid tfdt");
    let at = tfdt.as_ptr().addr() - part.as_ptr().addr() + 4;
    Ok((at, u64::from_be_bytes(tfdt[4..12].try_into().unwrap())))
}

fn mp4_payload<'a>(mut boxes: &'a [u8], tag: &[u8; 4]) -> Result<&'a [u8]> {
    while boxes.len() >= 8 {
        let size = u32::from_be_bytes(boxes[..4].try_into().unwrap()) as usize;
        ensure!((8..=boxes.len()).contains(&size), "invalid fMP4 child");
        if &boxes[4..8] == tag {
            return Ok(&boxes[8..size]);
        }
        boxes = &boxes[size..];
    }
    Err(anyhow!("missing fMP4 child"))
}

#[cfg(test)]
async fn encode(
    source: &Source,
    seg: u32,
    rate: u32,
    count: u32,
    mut emit: impl FnMut(usize, Bytes, Bytes),
) -> Result<()> {
    let mut encoder = Encoder::start(source, seg, rate)?;
    encoder.read_init().await?;
    for i in 0..count {
        let part = encoder.next(seg + i).await?;
        emit(i as usize, encoder.init.clone(), part);
    }
    encoder.finish().await
}

#[cfg(test)]
#[path = "remote_media.test.rs"]
mod tests;
