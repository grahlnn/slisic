use super::repo::{
    find_latest_active_task_for_url, get_task, has_active_tasks_for_urls, has_tasks,
    list_single_source_collection_tasks, list_tasks, list_tasks_by_statuses,
    mark_interrupted_tasks, save_task,
};
use crate::domain::downloads::model::{
    CollectionSourceKind, DownloadLeaf, DownloadLeafStatus, DownloadTask, DownloadTaskStatus,
    DownloadTrigger,
};
use crate::domain::playlists::PLAYLIST_DB_TEST_LOCK;
use appdb::connection::{reinit_db, reset_db};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::runtime::Runtime;

static DB_TEST_RT: LazyLock<Runtime> =
    LazyLock::new(|| Runtime::new().expect("download repo test runtime should be created"));

fn test_db_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();

    std::env::temp_dir().join(format!(
        "slisic_download_repo_test_{}_{}",
        std::process::id(),
        nanos
    ))
}

fn run_async<T>(fut: impl std::future::Future<Output = T>) -> T {
    DB_TEST_RT.block_on(fut)
}

fn acquire_db_test_lock() -> std::sync::MutexGuard<'static, ()> {
    PLAYLIST_DB_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn ensure_db() {
    reinit_db(test_db_path())
        .await
        .expect("download repo database should initialize");
}

fn sample_task(id: &str, url: &str, status: DownloadTaskStatus) -> DownloadTask {
    let mut task = DownloadTask::new(id.to_string(), url.to_string(), DownloadTrigger::Manual);
    task.status = status;
    if status != DownloadTaskStatus::Completed {
        let mut leaf = DownloadLeaf::new(format!("{id}-leaf"), format!("{url}/leaf"), 0);
        leaf.status = DownloadLeafStatus::Downloading;
        task.replace_leaf(leaf);
    }
    task
}

#[test]
fn save_and_load_task_round_trips_relation_backed_leafs() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        let task = save_task(sample_task(
            "task-roundtrip",
            "https://example.com/list",
            DownloadTaskStatus::Downloading,
        ))
        .await
        .expect("download task should save");

        let loaded = get_task(&task.id.to_string())
            .await
            .expect("download task should load");

        assert_eq!(loaded.id, task.id);
        assert_eq!(loaded.leafs.len(), 1);
        assert_eq!(loaded.leafs[0].id.to_string(), "task-roundtrip-leaf");

        reset_db();
    });
}

#[test]
fn save_and_load_task_normalizes_duplicate_residual_leafs() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        let mut task = DownloadTask::new(
            "task-duplicate-residual",
            "https://example.com/list",
            DownloadTrigger::Manual,
        );
        task.status = DownloadTaskStatus::Downloading;
        let mut first = DownloadLeaf::new("leaf-duplicate", "https://example.com/a", 0);
        let mut latest = DownloadLeaf::new("leaf-duplicate", "https://example.com/a", 0);
        let mut other = DownloadLeaf::new("leaf-other", "https://example.com/b", 1);
        first.status = DownloadLeafStatus::Queued;
        latest.status = DownloadLeafStatus::Probing;
        latest.title = Some("Latest residual state".to_string());
        other.status = DownloadLeafStatus::Failed;
        task.leafs = vec![first, other, latest];

        let saved = save_task(task)
            .await
            .expect("duplicate residual leaf task should save");
        let loaded = get_task(&saved.id.to_string())
            .await
            .expect("normalized task should load");

        assert_eq!(saved.leafs.len(), 2);
        assert_eq!(loaded.leafs.len(), 2);
        assert_eq!(loaded.total_leaves, 2);
        assert_eq!(loaded.failed_leaves, 1);
        let duplicate = loaded
            .leafs
            .iter()
            .find(|leaf| leaf.id.to_string() == "leaf-duplicate")
            .expect("duplicate identity should remain once");
        assert_eq!(duplicate.status, DownloadLeafStatus::Probing);
        assert_eq!(duplicate.title.as_deref(), Some("Latest residual state"));

        reset_db();
    });
}

#[test]
fn list_tasks_treats_missing_table_as_empty() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        let tasks = list_tasks()
            .await
            .expect("missing download task table should behave as empty");

        assert!(tasks.is_empty());

        reset_db();
    });
}

#[test]
fn find_latest_active_task_for_url_ignores_terminal_tasks() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        save_task(sample_task(
            "task-done",
            "https://example.com/list",
            DownloadTaskStatus::Completed,
        ))
        .await
        .expect("completed task should save");

        let active = save_task(sample_task(
            "task-live",
            "https://example.com/list",
            DownloadTaskStatus::Downloading,
        ))
        .await
        .expect("active task should save");

        let found = find_latest_active_task_for_url("https://example.com/list")
            .await
            .expect("active task lookup should succeed")
            .expect("active task should be found");

        assert_eq!(found.id, active.id);

        reset_db();
    });
}

#[test]
fn find_latest_active_task_for_url_uses_narrow_latest_active_lookup() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        let mut older = sample_task(
            "task-active-older",
            "https://example.com/list",
            DownloadTaskStatus::Resolving,
        );
        older.updated_at = "2026-06-02T00:00:01Z".to_string();
        save_task(older)
            .await
            .expect("older active task should save");

        let mut newer = sample_task(
            "task-active-newer",
            "https://example.com/list",
            DownloadTaskStatus::Downloading,
        );
        newer.updated_at = "2026-06-02T00:00:02Z".to_string();
        let newer = save_task(newer)
            .await
            .expect("newer active task should save");

        save_task(sample_task(
            "task-other-url",
            "https://example.com/other",
            DownloadTaskStatus::Downloading,
        ))
        .await
        .expect("other active task should save");

        let found = find_latest_active_task_for_url("https://example.com/list")
            .await
            .expect("active task lookup should succeed")
            .expect("active task should be found");

        assert_eq!(found.id, newer.id);

        reset_db();
    });
}

#[test]
fn mark_interrupted_tasks_is_noop_when_task_table_is_missing() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        let updated = mark_interrupted_tasks()
            .await
            .expect("missing download task table should behave as no interrupted tasks");

        assert!(updated.is_empty());

        reset_db();
    });
}

#[test]
fn mark_interrupted_tasks_moves_active_rows_into_interrupted_state() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        save_task(sample_task(
            "task-interrupt",
            "https://example.com/list",
            DownloadTaskStatus::Downloading,
        ))
        .await
        .expect("active task should save");
        save_task(sample_task(
            "task-complete",
            "https://example.com/other",
            DownloadTaskStatus::Completed,
        ))
        .await
        .expect("completed task should save");

        let updated = mark_interrupted_tasks()
            .await
            .expect("interrupt recovery should succeed");
        let tasks = list_tasks().await.expect("task listing should succeed");

        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].status, DownloadTaskStatus::Interrupted);
        assert_eq!(tasks.len(), 2);
        assert!(
            tasks
                .iter()
                .any(|task| task.id.to_string() == "task-interrupt")
        );
        assert!(
            tasks
                .iter()
                .any(|task| task.id.to_string() == "task-complete")
        );

        reset_db();
    });
}

#[test]
fn has_tasks_handles_missing_populated_and_empty_tables() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        assert!(
            !has_tasks()
                .await
                .expect("missing task table should report no tasks")
        );

        let saved = save_task(sample_task(
            "task-exists",
            "https://example.com/exists",
            DownloadTaskStatus::Completed,
        ))
        .await
        .expect("task should save");
        assert!(
            has_tasks()
                .await
                .expect("populated table should report tasks")
        );

        DownloadTask::delete(saved.id)
            .await
            .expect("task should delete");
        assert!(
            !has_tasks()
                .await
                .expect("empty table should report no tasks")
        );

        reset_db();
    });
}

#[test]
fn list_tasks_by_statuses_handles_missing_table_empty_filter_and_ordering() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        assert!(
            list_tasks_by_statuses(&[DownloadTaskStatus::AwaitingCredentials])
                .await
                .expect("missing table should return empty")
                .is_empty()
        );
        assert!(
            list_tasks_by_statuses(&[])
                .await
                .expect("empty status filter should return empty")
                .is_empty()
        );

        let mut completed = sample_task(
            "task-completed",
            "https://example.com/completed",
            DownloadTaskStatus::Completed,
        );
        completed.updated_at = "2026-06-02T00:00:05Z".to_string();
        save_task(completed)
            .await
            .expect("completed task should save");

        let mut awaiting = sample_task(
            "task-awaiting",
            "https://example.com/awaiting",
            DownloadTaskStatus::AwaitingCredentials,
        );
        awaiting.updated_at = "2026-06-02T00:00:01Z".to_string();
        save_task(awaiting)
            .await
            .expect("awaiting task should save");

        let mut interrupted = sample_task(
            "task-interrupted",
            "https://example.com/interrupted",
            DownloadTaskStatus::Interrupted,
        );
        interrupted.updated_at = "2026-06-02T00:00:02Z".to_string();
        save_task(interrupted)
            .await
            .expect("interrupted task should save");

        let mut downloading = sample_task(
            "task-downloading",
            "https://example.com/downloading",
            DownloadTaskStatus::Downloading,
        );
        downloading.updated_at = "2026-06-02T00:00:04Z".to_string();
        save_task(downloading)
            .await
            .expect("downloading task should save");

        let credential_tasks = list_tasks_by_statuses(&[DownloadTaskStatus::AwaitingCredentials])
            .await
            .expect("credential status query should succeed");
        assert_eq!(credential_tasks.len(), 1);
        assert_eq!(credential_tasks[0].id.to_string(), "task-awaiting");

        let recovery_tasks = list_tasks_by_statuses(&[
            DownloadTaskStatus::Queued,
            DownloadTaskStatus::Resolving,
            DownloadTaskStatus::Downloading,
            DownloadTaskStatus::Persisting,
            DownloadTaskStatus::Interrupted,
        ])
        .await
        .expect("recovery status query should succeed");
        let ids: Vec<String> = recovery_tasks
            .iter()
            .map(|task| task.id.to_string())
            .collect();
        assert_eq!(ids, vec!["task-downloading", "task-interrupted"]);

        reset_db();
    });
}

#[test]
fn has_active_tasks_for_urls_matches_active_tasks_and_active_leafs() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        assert!(
            !has_active_tasks_for_urls(&[])
                .await
                .expect("empty url list should return false")
        );
        assert!(
            !has_active_tasks_for_urls(&["https://example.com/missing".to_string()])
                .await
                .expect("missing table should return false")
        );

        // Active task without leaves yet (e.g. freshly queued, before has_leaf exists)
        let mut queued_no_leafs = DownloadTask::new(
            "task-queued-no-leafs",
            "https://example.com/queued-url",
            DownloadTrigger::Manual,
        );
        queued_no_leafs.status = DownloadTaskStatus::Queued;
        queued_no_leafs.collection_url = Some("https://example.com/queued-collection".to_string());
        save_task(queued_no_leafs)
            .await
            .expect("queued task without leaves should save");

        assert!(
            has_active_tasks_for_urls(&["https://example.com/queued-url".to_string()])
                .await
                .expect("active task url match should succeed")
        );
        assert!(
            has_active_tasks_for_urls(&["https://example.com/queued-collection".to_string()])
                .await
                .expect("active task collection_url match should succeed")
        );

        // Terminal task with only terminal leaves should NOT match
        let mut terminal_with_failed_leaf = DownloadTask::new(
            "task-terminal-failed-leaf",
            "https://example.com/terminal-url",
            DownloadTrigger::Manual,
        );
        terminal_with_failed_leaf.status = DownloadTaskStatus::CompletedWithErrors;
        let mut failed_leaf =
            DownloadLeaf::new("leaf-failed", "https://example.com/terminal-url/track-1", 0);
        failed_leaf.status = DownloadLeafStatus::Failed;
        terminal_with_failed_leaf.replace_leaf(failed_leaf);
        save_task(terminal_with_failed_leaf)
            .await
            .expect("terminal task with failed leaf should save");

        assert!(
            !has_active_tasks_for_urls(&["https://example.com/terminal-url".to_string()])
                .await
                .expect("terminal task with only failed leaf should return false")
        );

        // Terminal task with an active leaf (e.g. measuring_loudness) MUST match
        let mut terminal_with_active_leaf = DownloadTask::new(
            "task-terminal-active-leaf",
            "https://example.com/active-leaf-url",
            DownloadTrigger::Manual,
        );
        terminal_with_active_leaf.status = DownloadTaskStatus::Completed;
        terminal_with_active_leaf.collection_url =
            Some("https://example.com/active-leaf-collection".to_string());
        let mut active_leaf = DownloadLeaf::new(
            "leaf-measuring",
            "https://example.com/active-leaf-url/track-1",
            0,
        );
        active_leaf.status = DownloadLeafStatus::MeasuringLoudness;
        terminal_with_active_leaf.replace_leaf(active_leaf);
        save_task(terminal_with_active_leaf)
            .await
            .expect("terminal task with active leaf should save");

        assert!(
            has_active_tasks_for_urls(&["https://example.com/active-leaf-url".to_string()])
                .await
                .expect("active leaf url match should succeed")
        );
        assert!(
            has_active_tasks_for_urls(&["https://example.com/active-leaf-collection".to_string()])
                .await
                .expect("active leaf collection_url match should succeed")
        );
        assert!(
            !has_active_tasks_for_urls(&["https://example.com/unrelated".to_string()])
                .await
                .expect("unrelated url should return false")
        );

        reset_db();
    });
}

#[test]
fn list_single_source_collection_tasks_filters_and_orders_correctly() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        assert!(
            list_single_source_collection_tasks()
                .await
                .expect("missing table should return empty")
                .is_empty()
        );

        let mut single_older = sample_task(
            "task-single-older",
            "https://example.com/single-1",
            DownloadTaskStatus::Completed,
        );
        single_older.source_kind = Some(CollectionSourceKind::Single);
        single_older.collection_url = Some("https://example.com/col-1".to_string());
        single_older.updated_at = "2026-06-02T00:00:01Z".to_string();
        save_task(single_older)
            .await
            .expect("older single task should save");

        let mut single_newer = sample_task(
            "task-single-newer",
            "https://example.com/single-2",
            DownloadTaskStatus::Completed,
        );
        single_newer.source_kind = Some(CollectionSourceKind::Single);
        single_newer.collection_url = Some("https://example.com/col-2".to_string());
        single_newer.updated_at = "2026-06-02T00:00:03Z".to_string();
        save_task(single_newer)
            .await
            .expect("newer single task should save");

        let mut single_without_collection = sample_task(
            "task-single-no-col",
            "https://example.com/single-3",
            DownloadTaskStatus::Completed,
        );
        single_without_collection.source_kind = Some(CollectionSourceKind::Single);
        single_without_collection.collection_url = None;
        save_task(single_without_collection)
            .await
            .expect("single task without collection_url should save");

        let mut list_task = sample_task(
            "task-list",
            "https://example.com/list-1",
            DownloadTaskStatus::Completed,
        );
        list_task.source_kind = Some(CollectionSourceKind::List);
        list_task.collection_url = Some("https://example.com/col-list".to_string());
        save_task(list_task).await.expect("list task should save");

        let mut unknown_kind = sample_task(
            "task-unknown-kind",
            "https://example.com/unknown",
            DownloadTaskStatus::Completed,
        );
        unknown_kind.source_kind = None;
        unknown_kind.collection_url = Some("https://example.com/col-unknown".to_string());
        save_task(unknown_kind)
            .await
            .expect("unknown source_kind task should save");

        let tasks = list_single_source_collection_tasks()
            .await
            .expect("single-source collection task query should succeed");
        let ids: Vec<String> = tasks.iter().map(|task| task.id.to_string()).collect();
        assert_eq!(ids, vec!["task-single-newer", "task-single-older"]);

        reset_db();
    });
}

#[test]
#[ignore = "latency benchmark seeding 500 completed tasks with leaves"]
fn targeted_queries_outperform_unbounded_list_tasks_with_large_history() {
    let _guard = acquire_db_test_lock();

    run_async(async {
        ensure_db().await;

        for idx in 0..500 {
            let mut task = DownloadTask::new(
                format!("task-hist-{idx}"),
                format!("https://example.com/history/{idx}"),
                DownloadTrigger::Manual,
            );
            task.status = DownloadTaskStatus::Completed;
            task.collection_url = Some(format!("https://example.com/history/{idx}"));
            task.source_kind = Some(CollectionSourceKind::List);
            let mut leaf = DownloadLeaf::new(
                format!("leaf-hist-{idx}"),
                format!("https://example.com/history/{idx}/leaf"),
                0,
            );
            leaf.status = DownloadLeafStatus::Failed;
            task.replace_leaf(leaf);
            save_task(task).await.expect("historical task should save");
        }

        for idx in 0..2 {
            let mut active = sample_task(
                &format!("task-active-{idx}"),
                &format!("https://example.com/active/{idx}"),
                DownloadTaskStatus::Downloading,
            );
            active.collection_url = Some(format!("https://example.com/active/{idx}"));
            save_task(active).await.expect("active task should save");
        }

        let start = Instant::now();
        let all_tasks = list_tasks()
            .await
            .expect("unbounded list_tasks should succeed");
        let unbounded_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(all_tasks.len(), 502);

        let start = Instant::now();
        let exists = has_tasks().await.expect("has_tasks should succeed");
        let has_tasks_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert!(exists);

        let start = Instant::now();
        let active_for_url =
            has_active_tasks_for_urls(&["https://example.com/active/1".to_string()])
                .await
                .expect("has_active_tasks_for_urls should succeed");
        let active_check_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert!(active_for_url);

        let start = Instant::now();
        let recoverable = list_tasks_by_statuses(&[
            DownloadTaskStatus::Queued,
            DownloadTaskStatus::Resolving,
            DownloadTaskStatus::Downloading,
            DownloadTaskStatus::Persisting,
            DownloadTaskStatus::Interrupted,
        ])
        .await
        .expect("list_tasks_by_statuses should succeed");
        let recovery_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(recoverable.len(), 2);

        println!(
            "Benchmark (500 completed tasks with leaves + 2 active): list_tasks={unbounded_ms:.2}ms, has_tasks={has_tasks_ms:.2}ms, has_active_tasks_for_urls={active_check_ms:.2}ms, list_tasks_by_statuses={recovery_ms:.2}ms"
        );

        reset_db();
    });
}
