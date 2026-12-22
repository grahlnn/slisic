use super::binaries::{
    ArchiveKind, BinaryInstallState, BinaryMaintenanceActivity, DownloadPlan, GitHubLatestRelease,
    GitHubLatestReleaseAsset, GitHubReleaseAssetMatcher, ManagedBinary, RemoteIdentity,
    StagedBinary, acquire_managed_binary_foreground_usage, acquire_managed_binary_usage,
    activate_managed_binary_if_idle, activate_staged_binary, binary_http_retry_delay,
    build_ffmpeg_plan_for_target, build_github_api_url, build_github_download_url,
    build_ytdlp_plan_from_release, checksum_for_plan, managed_binary_usage_snapshot,
    needs_install_or_update, parse_github_asset_digest, parse_sha256, read_binary_version,
    release_asset_matcher_matches, select_release_asset_name, should_retry_binary_http_status,
    stage_binary_update_in_dir, wait_for_managed_binary_foreground_release_async,
    with_binary_kind_lock,
};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static BINARY_USAGE_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn temp_binary_test_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock should be after epoch")
        .as_nanos();

    std::env::temp_dir().join(format!(
        "slisic-binary-{prefix}-{}-{nanos}",
        std::process::id()
    ))
}

fn version_probe_fixture(root: &std::path::Path, stdout: &str, exit_code: u32) -> PathBuf {
    std::fs::create_dir_all(root).expect("probe directory should be created");
    #[cfg(windows)]
    let (name, script) = (
        "probe.cmd",
        format!(
            "@echo off\r\n{}exit /b {exit_code}\r\n",
            if stdout.is_empty() {
                String::new()
            } else {
                format!("echo {stdout}\r\n")
            }
        ),
    );
    #[cfg(not(windows))]
    let (name, script) = (
        "probe",
        format!("#!/bin/sh\nprintf '%s' '{stdout}'\nexit {exit_code}\n"),
    );
    let path = root.join(name);
    std::fs::write(&path, script).expect("probe script should be written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("probe should be executable");
    }
    path
}

#[test]
fn binary_version_probe_rejects_failed_process_even_with_version_output() {
    let root = temp_binary_test_dir("version-failed");
    let executable = version_probe_fixture(&root, "ffmpeg version N-test", 19);
    let error = read_binary_version(ManagedBinary::Ffmpeg, &executable)
        .expect_err("a failed probe must not produce a version for activation");
    assert!(error.contains("version probe failed"));
    assert!(error.contains("19") || error.contains("0x13"));
    std::fs::remove_dir_all(root).expect("probe directory should be removed");
}

#[test]
fn binary_version_probe_rejects_success_without_version_output() {
    let root = temp_binary_test_dir("version-empty");
    let executable = version_probe_fixture(&root, "", 0);
    for kind in [ManagedBinary::Ffmpeg, ManagedBinary::YtDlp] {
        let error = read_binary_version(kind, &executable)
            .expect_err("an empty successful probe must not be accepted for activation");
        assert!(error.contains("returned no version"));
    }
    std::fs::remove_dir_all(root).expect("probe directory should be removed");
}

#[test]
fn binary_version_probe_preserves_successful_ffmpeg_and_ytdlp_versions() {
    let root = temp_binary_test_dir("version-ready");
    for (kind, output, expected) in [
        (
            ManagedBinary::Ffmpeg,
            "ffmpeg version N-test Copyright",
            "N-test",
        ),
        (ManagedBinary::YtDlp, "2026.09.08", "2026.09.08"),
    ] {
        let executable = version_probe_fixture(&root, output, 0);
        assert_eq!(read_binary_version(kind, &executable).unwrap(), expected);
    }
    std::fs::remove_dir_all(root).expect("probe directory should be removed");
}

#[test]
fn build_github_download_url_uses_official_github_base() {
    let url = build_github_download_url("yt-dlp", "yt-dlp", "releases/latest/download/yt-dlp.exe");

    assert_eq!(
        url,
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
    );
}

#[test]
fn build_github_api_url_uses_the_official_release_metadata_endpoint() {
    let url = build_github_api_url("BtbN", "FFmpeg-Builds", "releases/latest");

    assert_eq!(
        url,
        "https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/latest"
    );
}

#[test]
fn parse_sha256_extracts_matching_asset_hash() {
    let sums = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  other-file\n\
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  yt-dlp.exe\n";

    let hash = parse_sha256(sums, "yt-dlp.exe");

    assert_eq!(
        hash.as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
}

#[test]
fn binary_http_retry_policy_retries_only_transient_statuses() {
    assert!(should_retry_binary_http_status(
        reqwest::StatusCode::REQUEST_TIMEOUT
    ));
    assert!(should_retry_binary_http_status(
        reqwest::StatusCode::TOO_MANY_REQUESTS
    ));
    assert!(should_retry_binary_http_status(
        reqwest::StatusCode::BAD_GATEWAY
    ));
    assert!(should_retry_binary_http_status(
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    ));

    assert!(!should_retry_binary_http_status(reqwest::StatusCode::OK));
    assert!(!should_retry_binary_http_status(
        reqwest::StatusCode::UNAUTHORIZED
    ));
    assert!(!should_retry_binary_http_status(
        reqwest::StatusCode::NOT_FOUND
    ));
}

#[test]
fn binary_http_retry_delay_is_bounded_and_increasing() {
    assert_eq!(binary_http_retry_delay(0), Duration::from_millis(350));
    assert_eq!(binary_http_retry_delay(1), Duration::from_millis(700));
    assert_eq!(binary_http_retry_delay(2), Duration::from_millis(1050));
}

#[test]
fn release_asset_matcher_matches_exact_and_suffix_rules() {
    assert!(release_asset_matcher_matches(
        GitHubReleaseAssetMatcher::Exact("yt-dlp.exe"),
        "yt-dlp.exe"
    ));
    assert!(!release_asset_matcher_matches(
        GitHubReleaseAssetMatcher::Exact("yt-dlp.exe"),
        "yt-dlp_x86.exe"
    ));
    assert!(release_asset_matcher_matches(
        GitHubReleaseAssetMatcher::Suffix("-win64-gpl.zip"),
        "ffmpeg-N-124055-gc67a4554d1-win64-gpl.zip"
    ));
    assert!(!release_asset_matcher_matches(
        GitHubReleaseAssetMatcher::Suffix("-win64-gpl.zip"),
        "ffmpeg-N-124055-gc67a4554d1-win64-gpl-shared.zip"
    ));
}

#[test]
fn select_release_asset_name_picks_the_current_release_asset_without_hardcoding_build_ids() {
    let assets = vec![
        GitHubLatestReleaseAsset {
            name: "ffmpeg-N-124055-gc67a4554d1-win64-gpl-shared.zip".to_string(),
            ..Default::default()
        },
        GitHubLatestReleaseAsset {
            name: "ffmpeg-N-124055-gc67a4554d1-win64-gpl.zip".to_string(),
            ..Default::default()
        },
    ];

    let selected =
        select_release_asset_name(&assets, GitHubReleaseAssetMatcher::Suffix("-win64-gpl.zip"))
            .expect("suffix matcher should resolve the non-shared win64 gpl asset");

    assert_eq!(selected, "ffmpeg-N-124055-gc67a4554d1-win64-gpl.zip");
}

#[test]
fn select_release_asset_name_picks_full_static_zip_from_release_assets() {
    let assets = vec![
        GitHubLatestReleaseAsset {
            name: "ffmpeg-9.0.1-essentials_build.zip".to_string(),
            ..Default::default()
        },
        GitHubLatestReleaseAsset {
            name: "ffmpeg-9.0.1-full_build-shared.zip".to_string(),
            ..Default::default()
        },
        GitHubLatestReleaseAsset {
            name: "ffmpeg-9.0.1-full_build.7z".to_string(),
            ..Default::default()
        },
        GitHubLatestReleaseAsset {
            name: "ffmpeg-9.0.1-full_build.zip".to_string(),
            ..Default::default()
        },
    ];

    assert_eq!(
        select_release_asset_name(
            &assets,
            GitHubReleaseAssetMatcher::Suffix("-full_build.zip"),
        )
        .expect("full static ZIP should be selected"),
        "ffmpeg-9.0.1-full_build.zip",
    );
}

#[test]
fn needs_install_or_update_forces_first_managed_sync_without_state() {
    let remote = RemoteIdentity {
        etag: Some("\"etag-1\"".to_string()),
        last_modified: Some("Sat, 11 Apr 2026 08:59:22 GMT".to_string()),
        content_length: Some(42),
    };

    assert!(needs_install_or_update(true, None, &remote));
}

#[test]
fn needs_install_or_update_skips_when_remote_identity_matches_state() {
    let remote = RemoteIdentity {
        etag: Some("\"etag-1\"".to_string()),
        last_modified: Some("Sat, 11 Apr 2026 08:59:22 GMT".to_string()),
        content_length: Some(42),
    };
    let state = BinaryInstallState {
        remote: remote.clone(),
        installed_version: Some("2026.04.10".to_string()),
    };

    assert!(!needs_install_or_update(true, Some(&state), &remote));
}

#[test]
fn needs_install_or_update_detects_remote_identity_change() {
    let remote = RemoteIdentity {
        etag: Some("\"etag-2\"".to_string()),
        last_modified: Some("Sat, 11 Apr 2026 08:59:22 GMT".to_string()),
        content_length: Some(42),
    };
    let state = BinaryInstallState {
        remote: RemoteIdentity {
            etag: Some("\"etag-1\"".to_string()),
            last_modified: Some("Sat, 11 Apr 2026 08:59:22 GMT".to_string()),
            content_length: Some(42),
        },
        installed_version: Some("2026.04.10".to_string()),
    };

    assert!(needs_install_or_update(true, Some(&state), &remote));
}

#[test]
fn binary_kind_lock_serializes_same_binary_operations() {
    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();

    for _ in 0..2 {
        let active = Arc::clone(&active);
        let max_seen = Arc::clone(&max_seen);
        handles.push(thread::spawn(move || {
            with_binary_kind_lock(ManagedBinary::YtDlp, || {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                let mut observed = max_seen.load(Ordering::SeqCst);
                while current > observed
                    && max_seen
                        .compare_exchange(observed, current, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                {
                    observed = max_seen.load(Ordering::SeqCst);
                }

                thread::sleep(Duration::from_millis(40));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            })
            .expect("same-kind locked work should succeed");
        }));
    }

    for handle in handles {
        handle.join().expect("same-kind worker should join");
    }

    assert_eq!(
        max_seen.load(Ordering::SeqCst),
        1,
        "the same managed binary should never execute two operations concurrently"
    );
}

#[test]
fn binary_kind_lock_allows_different_binaries_to_progress_independently() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_ffmpeg_tx, release_ffmpeg_rx) = mpsc::channel();
    let (release_ytdlp_tx, release_ytdlp_rx) = mpsc::channel();

    let ffmpeg_tx = entered_tx.clone();
    let ffmpeg = thread::spawn(move || {
        with_binary_kind_lock(ManagedBinary::Ffmpeg, || {
            ffmpeg_tx
                .send("ffmpeg")
                .expect("ffmpeg enter signal should send");
            release_ffmpeg_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("ffmpeg release should arrive");
            Ok(())
        })
        .expect("ffmpeg locked work should succeed");
    });

    let ytdlp = thread::spawn(move || {
        with_binary_kind_lock(ManagedBinary::YtDlp, || {
            entered_tx
                .send("yt-dlp")
                .expect("yt-dlp enter signal should send");
            release_ytdlp_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("yt-dlp release should arrive");
            Ok(())
        })
        .expect("yt-dlp locked work should succeed");
    });

    let first = entered_rx
        .recv_timeout(Duration::from_millis(300))
        .expect("first binary should enter promptly");
    let second = entered_rx
        .recv_timeout(Duration::from_millis(300))
        .expect("different binary should not be blocked by the first lock");

    assert_ne!(first, second, "two different binaries should both enter");

    release_ffmpeg_tx
        .send(())
        .expect("ffmpeg release should send");
    release_ytdlp_tx
        .send(())
        .expect("yt-dlp release should send");

    ffmpeg.join().expect("ffmpeg worker should join");
    ytdlp.join().expect("yt-dlp worker should join");
}

#[test]
fn binary_maintenance_activity_reports_busy_by_binary_usage_kind() {
    let _test_lock = BINARY_USAGE_TEST_LOCK.lock().expect("usage test lock");
    let activity = BinaryMaintenanceActivity::new();

    assert!(!activity.snapshot(ManagedBinary::Ffmpeg).is_busy());
    assert!(!activity.snapshot(ManagedBinary::YtDlp).is_busy());

    let player = acquire_managed_binary_usage(ManagedBinary::Ffmpeg, "test_player");
    assert!(activity.snapshot(ManagedBinary::Ffmpeg).is_busy());
    assert!(!activity.snapshot(ManagedBinary::YtDlp).is_busy());
    assert_eq!(
        managed_binary_usage_snapshot(ManagedBinary::Ffmpeg).owners[0].owner,
        "test_player"
    );

    let waveform = acquire_managed_binary_usage(ManagedBinary::Ffmpeg, "test_player");
    assert_eq!(
        managed_binary_usage_snapshot(ManagedBinary::Ffmpeg).owners[0].count,
        2
    );

    drop(player);
    assert_eq!(
        managed_binary_usage_snapshot(ManagedBinary::Ffmpeg).owners[0].count,
        1
    );

    let probe = acquire_managed_binary_usage(ManagedBinary::YtDlp, "test_downloads_probe");
    assert!(activity.snapshot(ManagedBinary::Ffmpeg).is_busy());
    assert!(activity.snapshot(ManagedBinary::YtDlp).is_busy());

    drop(waveform);
    assert!(!activity.snapshot(ManagedBinary::Ffmpeg).is_busy());
    assert!(activity.snapshot(ManagedBinary::YtDlp).is_busy());

    drop(probe);
    assert!(!activity.snapshot(ManagedBinary::Ffmpeg).is_busy());
    assert!(!activity.snapshot(ManagedBinary::YtDlp).is_busy());
}

#[test]
fn activate_managed_binary_if_idle_runs_only_without_active_usage() {
    let _test_lock = BINARY_USAGE_TEST_LOCK.lock().expect("usage test lock");
    let _usage = acquire_managed_binary_usage(ManagedBinary::Ffmpeg, "test_activation_blocker");

    let blocked: Option<&'static str> =
        activate_managed_binary_if_idle(ManagedBinary::Ffmpeg, || {
            Err("activation should not run while usage is active".to_string())
        })
        .expect("busy activation check should not fail");

    assert!(blocked.is_none());
    drop(_usage);

    let activated = activate_managed_binary_if_idle(ManagedBinary::Ffmpeg, || Ok("activated"))
        .expect("idle activation check should run work");

    assert_eq!(activated, Some("activated"));
}

#[test]
fn activate_staged_binary_replaces_current_binary_only_when_called() {
    let root = temp_binary_test_dir("activation");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("temp activation root should be created");

    let install_path = root.join("yt-dlp.exe");
    let staged_dir = root.join("staged");
    let staged_path = staged_dir.join("yt-dlp.exe");
    let state_path = root.join("yt-dlp.state.json");
    std::fs::create_dir_all(&staged_dir).expect("staged dir should be created");
    std::fs::write(&install_path, b"old").expect("old binary should be written");
    std::fs::write(&staged_path, b"new").expect("staged binary should be written");

    let staged = StagedBinary {
        executable_path: staged_path,
        remote: RemoteIdentity {
            etag: Some("\"next\"".to_string()),
            last_modified: None,
            content_length: Some(3),
        },
        stage_dir: staged_dir,
        version: "2026.05.02".to_string(),
    };

    activate_staged_binary(ManagedBinary::YtDlp, &install_path, &state_path, &staged)
        .expect("staged binary should activate");

    assert_eq!(
        std::fs::read(&install_path).expect("installed binary should read"),
        b"new"
    );
    let state = std::fs::read_to_string(&state_path).expect("state should be written");
    assert!(state.contains("2026.05.02"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn activate_staged_binary_keeps_current_binary_when_staged_source_is_missing() {
    let root = temp_binary_test_dir("activation-missing-source");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("temp activation root should be created");

    let install_path = root.join("ffmpeg.exe");
    let staged_dir = root.join("staged");
    let staged_path = staged_dir.join("ffmpeg.exe");
    let state_path = root.join("ffmpeg.state.json");
    std::fs::create_dir_all(&staged_dir).expect("staged dir should be created");
    std::fs::write(&install_path, b"old").expect("old binary should be written");

    let staged = StagedBinary {
        executable_path: staged_path,
        remote: RemoteIdentity {
            etag: Some("\"next\"".to_string()),
            last_modified: None,
            content_length: Some(3),
        },
        stage_dir: staged_dir,
        version: "N-124300".to_string(),
    };

    let result = activate_staged_binary(ManagedBinary::Ffmpeg, &install_path, &state_path, &staged);

    assert!(result.is_err());
    assert_eq!(
        std::fs::read(&install_path).expect("current binary should still read"),
        b"old"
    );
    assert!(
        !state_path.exists(),
        "failed activation should not record the staged version"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wait_for_managed_binary_foreground_release_async_yields_without_blocking_tokio_worker() {
    let _test_lock = BINARY_USAGE_TEST_LOCK.lock().expect("usage test lock");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .expect("single-worker tokio runtime should build");

    runtime.block_on(async {
        let guard = acquire_managed_binary_foreground_usage(ManagedBinary::Ffmpeg);
        let resumed = Arc::new(AtomicBool::new(false));
        let resumed_flag = Arc::clone(&resumed);

        let waiter = tokio::spawn(async move {
            wait_for_managed_binary_foreground_release_async(ManagedBinary::Ffmpeg).await;
            resumed_flag.store(true, Ordering::SeqCst);
            Instant::now()
        });

        tokio::task::yield_now().await;

        let timer_started = Instant::now();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let timer_elapsed = timer_started.elapsed();
        assert!(
            timer_elapsed < Duration::from_millis(50),
            "sibling Tokio timer should not stall while foreground guard is held (elapsed={timer_elapsed:?})"
        );
        assert!(
            !resumed.load(Ordering::SeqCst),
            "waiter must remain suspended while foreground guard is held"
        );

        let dropped_at = Instant::now();
        drop(guard);

        let resumed_at = tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .expect("waiter should resume promptly after foreground guard drops")
            .expect("waiter task should not panic");
        let wakeup_latency = resumed_at.saturating_duration_since(dropped_at);
        assert!(
            wakeup_latency < Duration::from_millis(20),
            "Notify-based waiter should wake immediately on guard drop (latency={wakeup_latency:?})"
        );
    });
}

#[test]
fn wait_for_managed_binary_foreground_release_async_waits_for_all_nested_guards_and_is_per_binary()
{
    let _test_lock = BINARY_USAGE_TEST_LOCK.lock().expect("usage test lock");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .expect("single-worker tokio runtime should build");

    runtime.block_on(async {
        let guard_a = acquire_managed_binary_foreground_usage(ManagedBinary::Ffmpeg);
        let guard_b = acquire_managed_binary_foreground_usage(ManagedBinary::Ffmpeg);

        tokio::time::timeout(
            Duration::from_millis(50),
            wait_for_managed_binary_foreground_release_async(ManagedBinary::YtDlp),
        )
        .await
        .expect("ffmpeg foreground guards must not block yt-dlp waiters");

        let resumed = Arc::new(AtomicBool::new(false));
        let resumed_flag = Arc::clone(&resumed);
        let waiter = tokio::spawn(async move {
            wait_for_managed_binary_foreground_release_async(ManagedBinary::Ffmpeg).await;
            resumed_flag.store(true, Ordering::SeqCst);
        });

        tokio::task::yield_now().await;
        drop(guard_a);
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(
            !resumed.load(Ordering::SeqCst),
            "waiter must stay suspended until the last foreground guard drops"
        );

        drop(guard_b);
        tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .expect("waiter should resume once all foreground guards drop")
            .expect("waiter task should not panic");
        assert!(resumed.load(Ordering::SeqCst));
    });
}

#[test]
fn spawn_blocking_binary_kind_lock_does_not_stall_sibling_tokio_timer() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .expect("single-worker tokio runtime should build");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let holder = thread::spawn(move || {
        with_binary_kind_lock(ManagedBinary::YtDlp, || {
            entered_tx.send(()).expect("lock enter signal should send");
            release_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("lock release signal should arrive");
            Ok(())
        })
        .expect("holder locked work should succeed");
    });

    entered_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("holder should acquire binary operation lock");

    runtime.block_on(async {
        let waiter = tokio::spawn(async {
            tokio::task::spawn_blocking(|| with_binary_kind_lock(ManagedBinary::YtDlp, || Ok(())))
                .await
                .expect("spawn_blocking task should join")
                .expect("contended binary kind lock should succeed after release");
        });

        tokio::task::yield_now().await;

        let timer_started = Instant::now();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let timer_elapsed = timer_started.elapsed();
        assert!(
            timer_elapsed < Duration::from_millis(50),
            "sibling Tokio timer should stay responsive while spawn_blocking waits on binary operation lock (elapsed={timer_elapsed:?})"
        );

        release_tx.send(()).expect("lock release signal should send");
        tokio::time::timeout(Duration::from_millis(500), waiter)
            .await
            .expect("spawn_blocking waiter should complete after lock release")
            .expect("waiter task should not panic");
    });

    holder.join().expect("holder thread should join");
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

struct MockHttpServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHttpServer {
    fn start(
        handler: impl Fn(&str) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
    ) -> Self {
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("mock HTTP server should bind localhost");
        let port = listener
            .local_addr()
            .expect("mock HTTP server should have local addr")
            .port();
        listener
            .set_nonblocking(true)
            .expect("mock HTTP server should be non-blocking");

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !shutdown_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0_u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, reason, body) = handler(path);
                        let header = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            shutdown,
            handle: Some(handle),
        }
    }
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn mock_http_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("mock HTTP client should build")
}

#[test]
fn parse_sha256_requires_exact_filename_and_rejects_suffix_collisions() {
    let sums = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  evil-yt-dlp.exe\n\
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  subdir/yt-dlp.exe\n\
cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc  yt-dlp.exe extra\n";

    assert_eq!(parse_sha256(sums, "yt-dlp.exe"), None);
    assert_eq!(parse_sha256(sums, ""), None);

    let binary_mode =
        "DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD *yt-dlp.exe\n";
    assert_eq!(
        parse_sha256(binary_mode, "yt-dlp.exe").as_deref(),
        Some("dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd")
    );

    let dot_slash =
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee  ./yt-dlp.exe\n";
    assert_eq!(
        parse_sha256(dot_slash, "yt-dlp.exe").as_deref(),
        Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee")
    );
}

#[test]
fn parse_github_asset_digest_validates_sha256_prefix_and_hex() {
    let valid = GitHubLatestReleaseAsset {
        name: "ffmpeg.zip".to_string(),
        digest: Some(
            "sha256:ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789".to_string(),
        ),
        ..Default::default()
    };
    assert_eq!(
        parse_github_asset_digest(&valid).unwrap().as_deref(),
        Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
    );

    let missing = GitHubLatestReleaseAsset {
        name: "ffmpeg.zip".to_string(),
        digest: None,
        ..Default::default()
    };
    assert_eq!(parse_github_asset_digest(&missing).unwrap(), None);

    let wrong_algo = GitHubLatestReleaseAsset {
        name: "ffmpeg.zip".to_string(),
        digest: Some("md5:0123456789abcdef".to_string()),
        ..Default::default()
    };
    assert!(parse_github_asset_digest(&wrong_algo).is_err());

    let short_hex = GitHubLatestReleaseAsset {
        name: "ffmpeg.zip".to_string(),
        digest: Some("sha256:abcd".to_string()),
        ..Default::default()
    };
    assert!(parse_github_asset_digest(&short_hex).is_err());
}

#[test]
fn ytdlp_plan_uses_official_github_urls_for_binary_and_checksums() {
    let hash = "1111111111111111111111111111111111111111111111111111111111111111";
    let release = GitHubLatestRelease {
        assets: vec![
            GitHubLatestReleaseAsset {
                name: "yt-dlp_linux".to_string(),
                digest: Some(format!("sha256:{hash}")),
                browser_download_url: Some(
                    "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/yt-dlp_linux"
                        .to_string(),
                ),
            },
            GitHubLatestReleaseAsset {
                name: "SHA2-256SUMS".to_string(),
                digest: None,
                browser_download_url: Some(
                    "https://github.com/yt-dlp/yt-dlp/releases/download/2026.12.12/SHA2-256SUMS"
                        .to_string(),
                ),
            },
        ],
    };

    let plan = build_ytdlp_plan_from_release("linux", "x86_64", &release)
        .expect("yt-dlp plan should resolve");
    assert!(plan.download_url.starts_with("https://github.com/"));
    assert!(
        plan.checksum_url
            .as_deref()
            .unwrap()
            .starts_with("https://github.com/")
    );
    assert!(!plan.download_url.contains("xget.r2g2.org"));
    assert!(!plan.checksum_url.as_deref().unwrap().contains("xget.r2g2.org"));
    assert_eq!(plan.expected_sha256.as_deref(), Some(hash));
    assert_eq!(plan.checksum_asset_name.as_deref(), Some("yt-dlp_linux"));
}

#[test]
fn ffmpeg_plans_require_verified_digests_across_all_platforms() {
    let win_hash = "2222222222222222222222222222222222222222222222222222222222222222";
    let win_plan = build_ffmpeg_plan_for_target("windows", "x86_64", |owner, repo| {
        assert_eq!((owner, repo), ("GyanD", "codexffmpeg"));
        Ok(GitHubLatestRelease {
            assets: vec![GitHubLatestReleaseAsset {
                name: "ffmpeg-9.1-full_build.zip".to_string(),
                digest: Some(format!("sha256:{win_hash}")),
                browser_download_url: Some(
                    "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-full_build.zip"
                        .to_string(),
                ),
            }],
        })
    })
    .expect("windows ffmpeg plan should include verified digest");
    assert!(win_plan.download_url.starts_with("https://github.com/"));
    assert_eq!(win_plan.expected_sha256.as_deref(), Some(win_hash));

    // Windows must fail closed when digest is missing
    let win_missing = build_ffmpeg_plan_for_target("windows", "x86_64", |_, _| {
        Ok(GitHubLatestRelease {
            assets: vec![GitHubLatestReleaseAsset {
                name: "ffmpeg-9.1-full_build.zip".to_string(),
                digest: None,
                browser_download_url: None,
            }],
        })
    });
    assert!(win_missing.is_err());

    // Linux x86_64 and aarch64
    let linux_hash = "3333333333333333333333333333333333333333333333333333333333333333";
    for (arch, asset_name) in [
        ("x86_64", "ffmpeg-master-latest-linux64-gpl.tar.xz"),
        ("aarch64", "ffmpeg-master-latest-linuxarm64-gpl.tar.xz"),
    ] {
        let plan = build_ffmpeg_plan_for_target("linux", arch, |owner, repo| {
            assert_eq!((owner, repo), ("BtbN", "FFmpeg-Builds"));
            Ok(GitHubLatestRelease {
                assets: vec![
                    GitHubLatestReleaseAsset {
                        name: asset_name.to_string(),
                        digest: Some(format!("sha256:{linux_hash}")),
                        browser_download_url: Some(format!(
                            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/{asset_name}"
                        )),
                    },
                    GitHubLatestReleaseAsset {
                        name: "checksums.sha256".to_string(),
                        digest: None,
                        browser_download_url: Some(
                            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/checksums.sha256"
                                .to_string(),
                        ),
                    },
                ],
            })
        })
        .expect("linux ffmpeg plan should include verified checksums");
        assert!(plan.download_url.starts_with("https://github.com/"));
        assert!(
            plan.checksum_url
                .as_deref()
                .unwrap()
                .starts_with("https://github.com/")
        );
        assert_eq!(plan.expected_sha256.as_deref(), Some(linux_hash));
        assert_eq!(plan.checksum_asset_name.as_deref(), Some(asset_name));
    }

    // Linux must fail closed when neither digest nor checksums.sha256 is present
    let linux_missing = build_ffmpeg_plan_for_target("linux", "x86_64", |_, _| {
        Ok(GitHubLatestRelease {
            assets: vec![GitHubLatestReleaseAsset {
                name: "ffmpeg-master-latest-linux64-gpl.tar.xz".to_string(),
                digest: None,
                browser_download_url: None,
            }],
        })
    });
    assert!(linux_missing.is_err());

    // macOS arm64 and x86_64 must use pinned release hashes, not unverified snapshot URLs
    for arch in ["aarch64", "x86_64"] {
        let plan = build_ffmpeg_plan_for_target("macos", arch, |_, _| {
            panic!("macos ffmpeg plan should not query GitHub API");
        })
        .expect("macos ffmpeg plan should resolve with pinned digest");
        assert!(!plan.download_url.contains("snapshot"));
        assert!(!plan.download_url.contains("evermeet.cx/ffmpeg/get/zip"));
        assert!(
            plan.expected_sha256
                .as_deref()
                .is_some_and(|h| h.len() == 64)
        );
    }
}

#[test]
fn stage_binary_update_fails_closed_when_checksum_returns_404_and_never_executes_binary() {
    let root = temp_binary_test_dir("stage-404");
    let canary = root.join("canary-executed");
    let canary_script = format!(
        "#!/bin/sh\ntouch '{}'\nprintf '2026.12.12'\n",
        canary.display()
    );
    let binary_bytes = canary_script.into_bytes();

    let server = MockHttpServer::start(move |path| {
        if path.ends_with("/SHA2-256SUMS") {
            (404, "Not Found", b"not found".to_vec())
        } else {
            (200, "OK", binary_bytes.clone())
        }
    });

    let plan = DownloadPlan {
        install_name: "yt-dlp",
        expected_sha256: None,
        checksum_asset_name: Some("yt-dlp_linux".to_string()),
        download_url: format!(
            "http://127.0.0.1:{}/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux",
            server.port
        ),
        checksum_url: Some(format!(
            "http://127.0.0.1:{}/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS",
            server.port
        )),
        archive_kind: ArchiveKind::Raw,
    };

    let client = mock_http_client();
    let result = stage_binary_update_in_dir(&root, ManagedBinary::YtDlp, &plan, &client);
    assert!(result.is_err(), "HTTP 404 on SHA2-256SUMS must fail closed");
    assert!(
        !canary.exists(),
        "unverified binary must never be executed when checksum fetch fails"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stage_binary_update_fails_closed_on_malformed_checksums_and_never_executes_binary() {
    let root = temp_binary_test_dir("stage-malformed-sums");
    let canary = root.join("canary-executed");
    let binary_bytes = format!(
        "#!/bin/sh\ntouch '{}'\nprintf '2026.12.12'\n",
        canary.display()
    )
    .into_bytes();

    let server = MockHttpServer::start(move |path| {
        if path.ends_with("/SHA2-256SUMS") {
            (200, "OK", b"not-a-valid-sha256  yt-dlp_linux\n".to_vec())
        } else {
            (200, "OK", binary_bytes.clone())
        }
    });

    let plan = DownloadPlan {
        install_name: "yt-dlp",
        expected_sha256: None,
        checksum_asset_name: Some("yt-dlp_linux".to_string()),
        download_url: format!("http://127.0.0.1:{}/yt-dlp_linux", server.port),
        checksum_url: Some(format!("http://127.0.0.1:{}/SHA2-256SUMS", server.port)),
        archive_kind: ArchiveKind::Raw,
    };

    let client = mock_http_client();
    let result = stage_binary_update_in_dir(&root, ManagedBinary::YtDlp, &plan, &client);
    assert!(result.is_err(), "malformed SHA2-256SUMS must fail closed");
    assert!(
        !canary.exists(),
        "unverified binary must never be executed when checksum file is malformed"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stage_binary_update_fails_closed_when_ffmpeg_plan_lacks_digest() {
    let root = temp_binary_test_dir("stage-missing-digest");
    let canary = root.join("canary-executed");
    let binary_bytes = format!(
        "#!/bin/sh\ntouch '{}'\nprintf 'ffmpeg version 9.1 Copyright'\n",
        canary.display()
    )
    .into_bytes();

    let server = MockHttpServer::start(move |_| (200, "OK", binary_bytes.clone()));

    let plan = DownloadPlan {
        install_name: "ffmpeg",
        expected_sha256: None,
        checksum_asset_name: None,
        download_url: format!("http://127.0.0.1:{}/ffmpeg.zip", server.port),
        checksum_url: None,
        archive_kind: ArchiveKind::Zip,
    };

    let client = mock_http_client();
    assert!(checksum_for_plan(&client, &plan).is_err());
    let result = stage_binary_update_in_dir(&root, ManagedBinary::Ffmpeg, &plan, &client);
    assert!(result.is_err(), "plan without digest must fail closed");
    assert!(
        !canary.exists(),
        "unverified ffmpeg binary must never be executed"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stage_binary_update_rejects_mismatched_sha256_deletes_staged_file_and_never_executes() {
    let root = temp_binary_test_dir("stage-mismatch");
    let canary = root.join("canary-executed");
    let binary_bytes = format!(
        "#!/bin/sh\ntouch '{}'\nprintf '2026.12.12'\n",
        canary.display()
    )
    .into_bytes();
    let wrong_hash = "0000000000000000000000000000000000000000000000000000000000000000";

    let server = MockHttpServer::start(move |path| {
        if path.ends_with("/SHA2-256SUMS") {
            (
                200,
                "OK",
                format!("{wrong_hash}  yt-dlp_linux\n").into_bytes(),
            )
        } else {
            (200, "OK", binary_bytes.clone())
        }
    });

    let plan = DownloadPlan {
        install_name: "yt-dlp",
        expected_sha256: None,
        checksum_asset_name: Some("yt-dlp_linux".to_string()),
        download_url: format!("http://127.0.0.1:{}/yt-dlp_linux", server.port),
        checksum_url: Some(format!("http://127.0.0.1:{}/SHA2-256SUMS", server.port)),
        archive_kind: ArchiveKind::Raw,
    };

    let client = mock_http_client();
    let err = stage_binary_update_in_dir(&root, ManagedBinary::YtDlp, &plan, &client)
        .err()
        .expect("sha256 mismatch must fail closed");
    assert!(err.contains("sha256 mismatch"), "unexpected error: {err}");
    assert!(
        !canary.exists(),
        "binary with mismatched sha256 must never be executed"
    );
    assert!(
        !root.join("yt-dlp.staged").exists(),
        "staged directory should be cleaned up on sha256 mismatch"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn stage_binary_update_succeeds_when_sha256_matches_checksum_file() {
    let root = temp_binary_test_dir("stage-valid");
    let binary_bytes = b"#!/bin/sh\nprintf '2026.12.12'\n".to_vec();
    let valid_hash = sha256_hex(&binary_bytes);
    let sums_body = format!("{valid_hash}  yt-dlp_linux\n").into_bytes();

    let server = MockHttpServer::start(move |path| {
        if path.ends_with("/SHA2-256SUMS") {
            (200, "OK", sums_body.clone())
        } else {
            (200, "OK", binary_bytes.clone())
        }
    });

    let plan = DownloadPlan {
        install_name: "yt-dlp",
        expected_sha256: Some(valid_hash),
        checksum_asset_name: Some("yt-dlp_linux".to_string()),
        download_url: format!("http://127.0.0.1:{}/yt-dlp_linux", server.port),
        checksum_url: Some(format!("http://127.0.0.1:{}/SHA2-256SUMS", server.port)),
        archive_kind: ArchiveKind::Raw,
    };

    let client = mock_http_client();
    let staged = stage_binary_update_in_dir(&root, ManagedBinary::YtDlp, &plan, &client)
        .expect("verified binary should stage successfully");
    assert_eq!(staged.version, "2026.12.12");
    assert!(staged.executable_path.exists());

    let _ = std::fs::remove_dir_all(&root);
}
