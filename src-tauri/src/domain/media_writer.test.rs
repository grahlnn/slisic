use super::*;
use crate::domain::media_wire::EOF;
#[test]
fn i07_edf_drains_frontier_before_later_fragments_and_repairs_preempt() {
    let mut q = Scheduler::default();
    let s = Segment {
        epoch: 1,
        track: 1,
        seg: 0,
        rate: 64,
        init: false,
    };
    for (id, track, seg) in [(4, 1, 0), (3, 0, 2), (2, 0, 1)] {
        let s = Segment { track, seg, ..s };
        assert!(q.reserve(id, s));
        *q.fresh.get_mut(&(track, seg, id)).unwrap() =
            Some((Asset::new(Bytes::from(vec![0; PAYLOAD + 1]), 0.), 0));
    }
    assert_eq!(q.pop().unwrap()[7], 2);
    q.repairs.push_back((
        1,
        Asset::new(Bytes::from_static(b"x"), 0.),
        VecDeque::from([0]),
    ));
    for (id, last) in [
        (1, true),
        (2, true),
        (3, false),
        (3, true),
        (4, false),
        (4, true),
    ] {
        let packet = q.pop().unwrap();
        assert_eq!(packet[7], id);
        assert_eq!(packet[15] & EOF != 0, last);
        assert_eq!(packet[14], u8::from(id == 1));
    }
    assert!(!q.ready());
}
#[test]
fn earlier_unresolved_slot_blocks_newer_bytes_until_cancelled() {
    let mut q = Scheduler::default();
    let s = Segment {
        epoch: 1,
        track: 0,
        seg: 0,
        rate: 64,
        init: false,
    };
    q.reserve(1, s);
    q.reserve(2, Segment { seg: 1, ..s });
    *q.fresh.get_mut(&(0, 1, 2)).unwrap() = Some((Asset::new(Bytes::from_static(b"b"), 0.), 0));
    assert!(q.pop().is_none());
    q.cancel(1);
    assert!(q.ready());
}

#[test]
fn writer_resumes_only_at_the_low_water_mark() {
    assert_eq!(available_credit(0), HIGH);
    assert_eq!(available_credit(LOW), HIGH - LOW);
    assert_eq!(available_credit(LOW + 1), 0);
    assert_eq!(available_credit(HIGH), 0);
}

#[test]
fn v3_03_repeat_nacks_reuse_history_until_cancel_or_eviction() {
    let store = MediaStore::new();
    let body = Bytes::from(vec![17; PAYLOAD + 5]);
    let key = store.seed_fragment(body.clone());
    let s = Segment {
        epoch: 1,
        track: 0,
        seg: 0,
        rate: 64,
        init: false,
    };
    let mut q = Scheduler::default();
    for id in 1..=MAX_REQUESTS as u32 + 1 {
        assert!(q.reserve(id, s));
        q.complete(id, s, Ok((key, body.clone())), 0.);
        while q.pop().is_some() {}
    }
    assert_eq!(q.history.len(), MAX_REQUESTS);
    q.nack(&store, 1, vec![0]);
    assert!(q.pop().is_none());
    for _ in 0..3 {
        q.nack(&store, 2, vec![1, 1]);
        let packet = q.pop().unwrap();
        assert_eq!(packet[14], 1);
        assert_eq!(&packet[HEADER..], &body[PAYLOAD..]);
        assert!(q.pop().is_none());
    }
    q.cancel(2);
    q.nack(&store, 2, vec![1]);
    assert!(q.pop().is_none());
}

#[test]
fn failure_replies_release_the_edf_slot_and_preserve_the_request_id() {
    let mut queue = Scheduler::default();
    let segment = Segment {
        epoch: 1,
        track: 1,
        seg: 2,
        rate: 64,
        init: false,
    };
    for (error, code) in [
        (FragmentError::Stale, "stale"),
        (FragmentError::Busy, "busy"),
        (FragmentError::EncodeError, "encode_error"),
        (FragmentError::InvalidSegment, "invalid_segment"),
    ] {
        assert!(queue.reserve(7, segment));
        let reply = queue
            .complete(7, segment, Err(error), 0.)
            .unwrap()
            .response(7);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reply).unwrap(),
            serde_json::json!({"type": "fragment_error", "id": 7, "code": code})
        );
        assert!(queue.fresh.is_empty());
        assert!(queue.complete(7, segment, Err(error), 0.).is_none());
    }
}
