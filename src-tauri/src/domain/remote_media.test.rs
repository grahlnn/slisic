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
    let mut canonical_asc = None;
    for rate in RATES {
        let mut received = 0;
        encode(&source, 0, rate, 2, |index, init, part| {
            assert_eq!(index, received);
            assert_eq!(&init[4..8], b"ftyp");
            assert_eq!(&part[4..8], b"moof");
            let len = u32::from_be_bytes(part[..4].try_into().unwrap()) as usize;
            assert_eq!(&part[len + 4..len + 8], b"mdat");
            assert!(len + 8 < part.len());
            let trun = mp4_payload(mp4_payload(&part[8..len], b"traf").unwrap(), b"trun").unwrap();
            assert_eq!(u32::from_be_bytes(trun[4..8].try_into().unwrap()), 96);
            assert_eq!(
                fragment_time(&part).unwrap().1,
                index as u64 * SEGMENT_SAMPLES
            );
            let esds = init
                .windows(5)
                .position(|bytes| bytes == [5, 128, 128, 128, 5])
                .unwrap();
            let asc = &init[esds + 5..esds + 10];
            assert_eq!(&asc[..2], &[0x11, 0x90]);
            assert_eq!(asc, canonical_asc.get_or_insert_with(|| asc.to_vec()));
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

struct ProbeFile(PathBuf);
impl Drop for ProbeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn composite() -> ProbeFile {
    use std::f64::consts::TAU;
    let hz = HZ;
    let data_bytes = 23 * hz * 4;
    let mut data = Vec::with_capacity(data_bytes as usize + 44);
    data.extend(b"RIFF");
    data.extend((36 + data_bytes).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend([1, 0, 2, 0]);
    data.extend(hz.to_le_bytes());
    data.extend((hz * 4).to_le_bytes());
    data.extend([4, 0, 16, 0]);
    data.extend(b"data");
    data.extend(data_bytes.to_le_bytes());
    for n in 0..23 * hz {
        let t = f64::from(n) / f64::from(hz);
        let env = 1.0 - 0.84 * ((t - 4.0) * 2.0).min((11.0 - t) * 2.0).clamp(0.0, 1.0);
        let left = 0.23 * (TAU * (473.0 * t + 0.74 * t * t)).sin()
            + 0.12 * (TAU * (977.0 * t + 0.49 * t * t) + 0.4).sin()
            + 0.08 * (TAU * (199.0 * t + 0.21 * t * t) + 0.6).sin();
        let right = 0.25 * (TAU * (509.0 * t + 0.68 * t * t) + 0.7).sin()
            + 0.11 * (TAU * (1181.0 * t + 0.28 * t * t)).sin()
            + 0.06 * (TAU * (257.0 * t + 0.18 * t * t) + 0.9).sin();
        for sample in [left, right] {
            data.extend(((sample * env * 32767.0).round() as i16).to_le_bytes());
        }
    }
    let file =
        ProbeFile(std::env::temp_dir().join(format!("slisic-seams-{}.wav", std::process::id())));
    std::fs::write(&file.0, data).unwrap();
    file
}

async fn pcm(binary: &Path, data: Vec<u8>) -> Vec<f32> {
    use tokio::io::AsyncWriteExt;
    let mut child = Command::new(binary)
        .args(["-v", "error", "-i", "pipe:0", "-f", "f32le", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let (_, output) = tokio::try_join!(
        async move {
            pipe.write_all(&data).await?;
            pipe.shutdown().await
        },
        child.wait_with_output()
    )
    .unwrap();
    assert!(output.status.success());
    output
        .stdout
        .chunks_exact(8)
        .map(|sample| f32::from_le_bytes(sample[..4].try_into().unwrap()))
        .collect()
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

#[tokio::test]
async fn continuous_store_and_warm_tier_switches_preserve_pcm_and_reap_encoders() {
    let fixture = composite();
    let managed = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|dir| dir.join("slisic/bin/ffmpeg.exe"))
        .filter(|p| p.is_file());
    let source = Source {
        ffmpeg_path: managed.unwrap_or_else(|| "ffmpeg".into()),
        file_path: fixture.0.clone(),
        start_ms: 137,
        end_ms: 137 + 11 * SEGMENT_MS,
        gain_db: -3.0,
    };
    let store = MediaStore::new();
    let asset = store.prepare_source(source.clone()).await.unwrap();
    assert_eq!(store.encoders.available_permits(), ENCODERS - 1);

    // Fetch after prewarm and through the former 8-fragment boundary using the same stream.
    let mut continuous = Vec::new();
    for i in 0..source.segments() {
        let key = Key(asset.key, i, RATES[0]);
        let request = store
            .request(&asset, key, i == 0, Consumer::Exclusive)
            .unwrap()
            .unwrap();
        continuous.extend_from_slice(&store.wait(key, i == 0, request).await.unwrap());
        if i + 1 < source.segments() {
            let cache = store.cache.lock().unwrap();
            assert_eq!(cache.streams[&(asset.key, RATES[0])].origin, 0);
        }
    }
    let mut reference = Vec::new();
    encode(
        &source,
        0,
        RATES[0],
        source.segments(),
        |i, header, part| {
            if i == 0 {
                reference.extend_from_slice(&header);
            }
            reference.extend_from_slice(&part);
        },
    )
    .await
    .unwrap();
    assert_eq!(continuous, reference);
    let fixed = pcm(&source.ffmpeg_path, continuous).await;
    for index in [1, 9] {
        let at = index * SEGMENT_SAMPLES as usize;
        let change = 20.0 * (rms(&fixed[at..at + 240]) / rms(&fixed[at - 240..at])).log10();
        let step = (fixed[at] - fixed[at - 1]).abs();
        eprintln!("same 64 k: segment {index}, RMS {change:.3} dB, adjacent step {step:.6} FS");
        assert!(change >= -1.5);
    }

    // Real warm launches at later, non-zero origins and one decoder across the tier changes.
    let mut switched = Vec::new();
    for i in 0..8 {
        let rate = RATES[(i / 2) as usize];
        let key = Key(asset.key, i, rate);
        let init = i == 0;
        let request = store
            .request(&asset, key, init, Consumer::Exclusive)
            .unwrap()
            .unwrap();
        let part = store.wait(key, init, request).await.unwrap();
        assert_eq!(
            fragment_time(&part).unwrap().1,
            u64::from(i) * SEGMENT_SAMPLES
        );
        switched.extend_from_slice(&part);
    }
    let samples = pcm(&source.ffmpeg_path, switched).await;
    for index in [2, 4, 6] {
        let at = index * SEGMENT_SAMPLES as usize;
        let change = 20.0 * (rms(&samples[at..at + 240]) / rms(&samples[at - 240..at])).log10();
        let step = (samples[at] - samples[at - 1]).abs();
        let baseline = 20.0 * (rms(&fixed[at..at + 240]) / rms(&fixed[at - 240..at])).log10();
        let min_rms = samples[at - 480..at + 480]
            .chunks_exact(48)
            .map(rms)
            .fold(f32::INFINITY, f32::min);
        eprintln!(
            "switch to {} k: segment {index}, RMS {change:.3} dB (reference {baseline:.3} dB), adjacent step {step:.6} FS, minimum 1 ms {:.2} dBFS",
            RATES[index / 2],
            20.0 * min_rms.log10()
        );
        assert!((change - baseline).abs() <= 0.5 && min_rms > 0.001);
    }
    let parked = timeout(
        Duration::from_secs(5),
        store.encoders.acquire_many((ENCODERS - 1) as u32),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(store.encoders.available_permits(), 0);
    drop(parked);

    // The last process is parked on stdout. Closing the store must kill and wait for it.
    store.clear();
    let all = timeout(
        Duration::from_secs(5),
        store.encoders.acquire_many(ENCODERS as u32),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(store.encoders.available_permits(), 0);
    drop(all);
    assert!(store.cache.lock().unwrap().streams.is_empty());
    eprintln!("all {ENCODERS} process permits returned after tier switches and store close");
}

#[tokio::test]
async fn compressed_audio_with_discontinuous_pts_keeps_the_sample_grid() {
    let ffmpeg = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|dir| dir.join("slisic/bin/ffmpeg.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "ffmpeg".into());
    for (name, hz, options) in [
        ("vbr.mp3", 44100, &["-q:a", "2"][..]),
        ("plain.m4a", 44100, &[][..]),
        (
            "offset.m4a",
            44100,
            &[
                "-af",
                r"asetpts=PTS+0.4/TB+gte(T\,2)*0.03/TB+gte(T\,4)*0.03/TB",
            ][..],
        ),
        ("offset.opus", 48000, &["-af", "asetpts=PTS+0.4/TB"][..]),
        ("plain.flac", 48000, &[][..]),
    ] {
        let file = ProbeFile(
            std::env::temp_dir().join(format!("slisic-grid-{}-{name}", std::process::id())),
        );
        let output = Command::new(&ffmpeg)
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=440:sample_rate={hz}:duration=8.2"),
            ])
            .args(options)
            .arg(&file.0)
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{name}: {:?}", output.stderr);
        let source = Source {
            ffmpeg_path: ffmpeg.clone(),
            file_path: file.0.clone(),
            start_ms: 0,
            end_ms: 8250,
            gain_db: 0.0,
        };
        let mut continuous = Vec::new();
        let mut switched = Vec::new();
        for start in [0, 2] {
            let mut encoder = Encoder::start(&source, start, RATES[0]).unwrap();
            assert_eq!(encoder.origin, start.saturating_sub(1));
            encoder.read_init().await.unwrap();
            let mut output = encoder.init.to_vec();
            for index in start..source.segments() {
                let part = encoder
                    .next(index)
                    .await
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
                assert_eq!(
                    fragment_time(&part).unwrap().1,
                    u64::from(index) * SEGMENT_SAMPLES,
                    "{name}"
                );
                if start == 0 && index < 2 {
                    switched.extend_from_slice(&part);
                }
                output.extend_from_slice(&part);
            }
            encoder.finish().await.unwrap();
            if start == 0 {
                continuous = output;
                switched.splice(..0, encoder.init.iter().copied());
            } else {
                switched.extend_from_slice(&output[encoder.init.len()..]);
            }
        }
        for stream in [continuous, switched] {
            let samples = pcm(&ffmpeg, stream).await;
            assert!(samples.len() >= 8250 * 48, "{name}");
            for seg in 1..source.segments() {
                let at = seg as usize * SEGMENT_SAMPLES as usize;
                let before = rms(&samples[at - 240..at]);
                let after = rms(&samples[at..at + 240]);
                assert!(
                    after > 0.01 && after / before > 0.75,
                    "{name}/{seg}: {before} -> {after}"
                );
            }
        }
    }
}
