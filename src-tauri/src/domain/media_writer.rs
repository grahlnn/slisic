use super::{
    media_wire::{Asset, FragmentError, HEADER, PAYLOAD, PROBE_MAGIC, Request, Segment},
    remote_media::{Key, MediaStore},
};
use bytes::Bytes;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Notify, mpsc};
use webrtc::data_channel::RTCDataChannel;

const MAX_REQUESTS: usize = 64;
const HIGH: usize = 16 * (HEADER + PAYLOAD);
const LOW: usize = HIGH / 2;

#[derive(Default)]
struct Scheduler {
    // An unresolved earlier deadline blocks later fragments, never a repair.
    fresh: BTreeMap<(u32, u32, u32), Option<(Asset, usize)>>,
    repairs: VecDeque<(u32, Asset, VecDeque<u16>)>,
    history: VecDeque<(u32, Segment, Key, f32)>,
}
impl Scheduler {
    fn reserve(&mut self, id: u32, s: Segment) -> bool {
        if self.fresh.len() >= MAX_REQUESTS || self.fresh.keys().any(|k| k.2 == id) {
            return false;
        }
        self.fresh.insert((s.track, s.seg, id), None);
        true
    }
    fn replay(&mut self, store: &MediaStore, id: u32, segment: Segment) -> bool {
        let Some(&(_, previous, key, loss)) = self.history.iter().find(|h| h.0 == id) else {
            return false;
        };
        let deadline = (segment.track, segment.seg, id);
        if previous == segment
            && self.fresh.len() < MAX_REQUESTS
            && !self.fresh.contains_key(&deadline)
            && let Some(body) = store.cached(key, segment.init)
        {
            self.fresh
                .insert(deadline, Some((Asset::new(body, loss), 0)));
        }
        true
    }
    fn complete(
        &mut self,
        id: u32,
        s: Segment,
        result: Result<(Key, Bytes), FragmentError>,
        loss: f32,
    ) -> Option<FragmentError> {
        let deadline = (s.track, s.seg, id);
        let slot = self.fresh.get_mut(&deadline)?;
        let (key, body) = match result {
            Ok(fragment) => fragment,
            Err(error) => {
                self.fresh.remove(&deadline);
                return Some(error);
            }
        };
        *slot = Some((Asset::new(body, loss), 0));
        if self.history.len() == MAX_REQUESTS {
            self.history.pop_front();
        }
        self.history.push_back((id, s, key, loss));
        None
    }
    fn nack(&mut self, store: &MediaStore, id: u32, mut missing: Vec<u16>) {
        let Some(&(_, s, key, loss)) = self.history.iter().find(|h| h.0 == id) else {
            return;
        };
        let Some(body) = store.cached(key, s.init) else {
            return;
        };
        let asset = Asset::new(body, loss);
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty()
            && (missing.last().copied().unwrap() as usize) < asset.data
            && self.repairs.len() < MAX_REQUESTS
        {
            if let Some((_, _, queued)) = self.repairs.iter_mut().find(|repair| repair.0 == id) {
                for seq in missing {
                    if !queued.contains(&seq) {
                        queued.push_back(seq);
                    }
                }
            } else {
                self.repairs.push_back((id, asset, missing.into()));
            }
        }
    }
    fn ready(&self) -> bool {
        !self.repairs.is_empty()
            || self
                .fresh
                .first_key_value()
                .is_some_and(|(_, s)| s.is_some())
    }
    fn pop(&mut self) -> Option<Bytes> {
        if let Some((id, a, missing)) = self.repairs.front_mut() {
            let seq = missing.pop_front()?;
            let packet = a.frame(*id, seq as usize, true, missing.is_empty());
            if missing.is_empty() {
                self.repairs.pop_front();
            }
            return Some(packet);
        }
        let mut entry = self.fresh.first_entry()?;
        let id = entry.key().2;
        let (a, seq) = entry.get_mut().as_mut()?;
        let last = *seq + 1 == a.data + a.parity;
        let packet = a.frame(id, *seq, false, last);
        *seq += 1;
        if last {
            entry.remove();
        }
        Some(packet)
    }
    fn cancel(&mut self, id: u32) {
        self.fresh.retain(|k, _| k.2 != id);
        self.repairs.retain(|r| r.0 != id);
        self.history.retain(|h| h.0 != id);
    }
}

pub(super) fn attach(channel: Arc<RTCDataChannel>, client: String, store: Arc<MediaStore>) {
    let (tx, requests) = mpsc::channel::<Request>(MAX_REQUESTS);
    let echo = Arc::downgrade(&channel);
    channel.on_message(Box::new(move |message| {
        if !message.is_string
            && message.data.len() == 8
            && message.data.starts_with(&PROBE_MAGIC.to_be_bytes())
            && let Some(channel) = echo.upgrade()
        {
            return Box::pin(async move {
                let _ = channel.send(&message.data).await;
            });
        }
        if message.is_string && message.data.len() <= 4096 {
            if let Ok(request) = serde_json::from_slice(&message.data) {
                let _ = tx.try_send(request);
            }
        }
        Box::pin(async {})
    }));
    let closed = Arc::new(Notify::new());
    let stop = closed.clone();
    channel.on_close(Box::new(move || {
        stop.notify_one();
        Box::pin(async {})
    }));
    // webrtc-rs calls on_data_channel before handle_open installs the
    // accepted SCTP stream. Register low-water callbacks on the live stream.
    let weak = Arc::downgrade(&channel);
    channel.on_open(Box::new(move || {
        Box::pin(async move {
            if let Some(channel) = weak.upgrade() {
                write_media(channel, client, store, requests, closed).await
            }
        })
    }));
}

async fn write_media(
    channel: Arc<RTCDataChannel>,
    client: String,
    store: Arc<MediaStore>,
    mut requests: mpsc::Receiver<Request>,
    closed: Arc<Notify>,
) {
    let wake = Arc::new(Notify::new());
    let low = wake.clone();
    channel.set_buffered_amount_low_threshold(LOW).await;
    channel
        .on_buffered_amount_low(Box::new(move || {
            low.notify_one();
            Box::pin(async {})
        }))
        .await;

    let mut jobs = FuturesUnordered::new();
    let mut scheduler = Scheduler::default();
    let mut credit = HIGH;
    loop {
        tokio::select! {
            biased;
            _ = closed.notified() => break,
            Some((id, s, result, loss)) = jobs.next(), if !jobs.is_empty() => {
                if let Some(error) = scheduler.complete(id, s, result, loss) {
                    tracing::warn!(client_id = client, req_id = id, epoch = s.epoch, track = s.track, seg = s.seg, rate = s.rate, code = error.code(), "remote fragment failed");
                    let _ = tokio::time::timeout(Duration::from_secs(10), channel.send_text(error.response(id))).await;
                }
            }
            request = requests.recv() => match request {
                Some(Request::Get { id, segment, loss })
                    if !scheduler.replay(&store, id, segment) && jobs.len() < MAX_REQUESTS && scheduler.reserve(id, segment) =>
                {
                    let store = store.clone();
                    let client = client.clone();
                    jobs.push(async move {
                        (id, segment, store.fetch(&client, segment).await, loss)
                    });
                }
                Some(Request::Nack { id, missing }) => scheduler.nack(&store, id, missing),
                Some(Request::Cancel { id }) => scheduler.cancel(id),
                None => break,
                _ => {}
            },
            _ = std::future::ready(()), if scheduler.ready() && credit >= HEADER + PAYLOAD => {
                let packet = scheduler.pop().unwrap();
                credit -= packet.len();
                let write = tokio::time::timeout(Duration::from_secs(10), channel.send(&packet));
                if !matches!(write.await, Ok(Ok(_))) { break }
                if credit < HEADER + PAYLOAD {
                    credit = available_credit(channel.buffered_amount().await);
                }
            }
            _ = wake.notified(), if credit == 0 => {
                credit = available_credit(channel.buffered_amount().await);
            }
        }
    }
    let _ = channel.close().await;
}

fn available_credit(used: usize) -> usize {
    if used <= LOW { HIGH - used } else { 0 }
}

#[cfg(test)]
#[path = "media_writer.test.rs"]
mod tests;
