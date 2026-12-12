use super::*;
#[tokio::test]
async fn incremental_mp4_reader_returns_without_waiting_for_eof() {
    use tokio::io::AsyncWriteExt;
    let (mut tx, mut rx) = tokio::io::duplex(128);
    tx.write_all(b"\0\0\0\tmoofA\0\0\0\tmdatB").await.unwrap();
    let mut buffer = BytesMut::new();
    read_box(&mut rx, b"moof", &mut buffer).await.unwrap();
    read_box(&mut rx, b"mdat", &mut buffer).await.unwrap();
    assert_eq!(buffer.len(), 18);
    tx.write_all(b"\xff\xff\xff\xffmoof").await.unwrap();
    assert!(read_box(&mut rx, b"moof", &mut buffer).await.is_err());
}
#[test]
fn bounded_cache_and_memory_only_repair() {
    let mut cache = Cache::default();
    for i in 0..500 {
        cache.put(
            Key(1, i, 64),
            Bytes::from_static(b"init"),
            Bytes::from(vec![0; 50000]),
        );
        assert!(cache.bytes <= CACHE_BYTES);
    }
    assert!(cache.get(Key(1, 0, 64), true).is_none());
    assert_eq!(cache.get(Key(1, 499, 64), true).unwrap().len(), 50004);
}
#[test]
fn replacement_invalidates_snapshot() {
    let store = MediaStore::new();
    let a = store.prepare("a").unwrap();
    let b = store.prepare("a").unwrap();
    assert!(b.epoch > a.epoch);
    assert_eq!(store.snapshot("a").unwrap().epoch, b.epoch);
}
#[tokio::test]
async fn ffmpeg_in_memory_clip_is_incremental_on_all_rungs() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // A URI keeps the WAV and both fMP4 fragments entirely in memory.
    let pcm: Vec<u8> = (0..18000)
        .map(|sample| {
            (128. + 100. * (std::f32::consts::TAU * sample as f32 * 440. / 4000.).sin()) as u8
        })
        .collect();
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + pcm.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(4000u32.to_le_bytes());
    wav.extend(4000u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(8u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((pcm.len() as u32).to_le_bytes());
    wav.extend(pcm);
    let source = Source {
        ffmpeg_path: "ffmpeg".into(),
        file_path: format!("data:audio/wav;base64,{}", STANDARD.encode(wav)).into(),
        start_ms: 200,
        end_ms: 4296,
        gain_db: -3.0,
    };
    for rate in RATES {
        let mut received = 0;
        encode(&source, 0, rate, 2, |index, init, part| {
            assert_eq!(index, received);
            assert_eq!(&init[4..8], b"ftyp");
            assert_eq!(&part[4..8], b"moof");
            let len = u32::from_be_bytes(part[..4].try_into().unwrap()) as usize;
            assert_eq!(&part[len + 4..len + 8], b"mdat");
            assert!((len + 8) * 50 < part.len());
            received += 1;
        })
        .await
        .unwrap();
        assert_eq!(received, 2);
    }
}
