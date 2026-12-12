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

impl MediaStore {
    pub(in crate::domain) fn seed_fragment(&self, data: Bytes) -> Key {
        let key = Key(1, 0, 64);
        self.cache.lock().unwrap().put(key, Bytes::new(), data);
        key
    }
}

#[tokio::test]
async fn v3_02_mp3_short_tail_produces_decodable_media_even_for_an_empty_seek() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mp3 = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=24000",
            "-t",
            "1950ms",
            "-b:a",
            "32k",
            "-f",
            "mp3",
            "pipe:1",
        ])
        .output()
        .await
        .unwrap();
    assert!(mp3.status.success());
    let input = format!("data:audio/mpeg;base64,{}", STANDARD.encode(&mp3.stdout));
    async fn decode(uri: &str) -> Vec<u8> {
        let decoded = Command::new("ffmpeg")
            .args([
                "-v", "error", "-i", uri, "-ac", "1", "-ar", "24000", "-f", "s16le", "pipe:1",
            ])
            .output()
            .await
            .unwrap();
        assert!(decoded.status.success());
        decoded.stdout
    }
    let actual = (decode(&input).await.len() / 48) as u32;
    let end_ms = actual + 50;
    assert!(actual < SEGMENT_MS && end_ms > SEGMENT_MS);
    let source = Source {
        ffmpeg_path: "ffmpeg".into(),
        file_path: input.into(),
        start_ms: 0,
        end_ms,
        gain_db: -3.,
    };
    for rate in RATES {
        for seg in [0, 1] {
            let mut parts = Vec::new();
            encode(&source, seg, rate, 2 - seg, |index, init, media| {
                assert_eq!(parts.len(), index);
                assert_eq!(&media[4..8], b"moof");
                parts.push([init, media].concat());
            })
            .await
            .unwrap();
            assert_eq!(parts.len(), (2 - seg) as usize);
            let uri = format!(
                "data:audio/mp4;base64,{}",
                STANDARD.encode(parts.last().unwrap())
            );
            let tail = decode(&uri).await;
            assert!(!tail.is_empty() && tail.len() <= 48 * 85);
            if seg == 1 {
                assert!(tail.iter().all(|&b| b == 0));
            }
        }
    }
    eprintln!("MP3 decoded {actual} ms, metadata {end_ms} ms, 4 rates x 2 tail windows");
}
