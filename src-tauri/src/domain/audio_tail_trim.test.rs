use super::{
    AudioTailTrimCandidate, AudioTailTrimFocusMusic, AudioTailTrimRequest, AudioTailTrimScopeKind,
    IncrementalAudioTailTrimState, PairTailMatch, TAIL_CLUSTER_MIN_DEGREE_FRACTION,
    TAIL_SIMILARITY_THRESHOLD, TailEvidenceFrame, TailEvidenceSignature,
    audio_style_training_input_from_trimmed_music, audio_tail_trim_key,
    audio_tail_trim_queue_insert_index_for_test,
    audio_tail_trim_source_completes_foreground_playable_gate_for_test,
    audio_tail_trim_source_requires_active_rerun_for_test, build_audio_tail_trim_focus_plan,
    build_audio_tail_trim_plan, build_pair_tail_matches, build_tail_attachments,
    clear_applied_absorbed_focus, completed_audio_tail_trim_opens_foreground_playable_gate_for_test,
    detect_common_tail_evidence, filter_unapplied_audio_tail_trim_plan,
    merge_audio_tail_trim_request, prioritize_audio_tail_trim_focus_candidate,
    read_audio_tail_trim_pending_task_file_for_test,
    remove_audio_tail_trim_pending_task_from_file_for_test, resolve_audio_tail_trim_evidence,
    select_audio_tail_trim_scope, select_dominant_tail_cluster,
    should_evaluate_audio_tail_trim_focus, take_next_audio_tail_trim_candidate,
    upsert_audio_tail_trim_pending_task_file_for_test,
};
use crate::domain::downloads::model::CollectionSourceKind;
use crate::domain::playlists::model::{Collection, CollectionGroupOwner, Group, Music};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_pending_path(test_name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();

    std::env::temp_dir()
        .join(format!(
            "slisic_audio_tail_trim_test_{}_{}",
            std::process::id(),
            nanos
        ))
        .join(test_name)
        .join("audio-tail-trim-pending.json")
}

fn request(collection_url: &str, save_root: &str) -> AudioTailTrimRequest {
    AudioTailTrimRequest {
        collection_url: collection_url.to_string(),
        source_kind: CollectionSourceKind::List,
        save_root: PathBuf::from(save_root),
        scope_group_url: None,
        focus_music: None,
    }
}

fn collection_owner() -> CollectionGroupOwner {
    CollectionGroupOwner {
        name: "Collection".to_string(),
        url: "https://example.com/collection".to_string(),
        folder: "Collection".to_string(),
        last_updated: "now".to_string(),
        enable_updates: None,
    }
}

fn group(url: &str, folder: &str) -> Group {
    Group {
        name: folder.to_string(),
        url: url.to_string(),
        collection: collection_owner(),
        folder: folder.to_string(),
    }
}

fn music(group: &Group, name: &str, path: &str, start_ms: u32, end_ms: u32) -> Music {
    Music {
        occurrence_id: String::new(),
        name: name.to_string(),
        alias: name.to_string(),
        group: group.clone(),
        canonical_music_id: format!("source:https://example.com/{name}:{start_ms}:{end_ms}"),
        url: format!("https://example.com/{name}"),
        path: Some(path.to_string()),
        start_ms,
        end_ms,
        liked: false,
        loudness_profile: None,
    }
}

fn collection_with_musics(musics: Vec<Music>) -> Collection {
    Collection {
        name: "Collection".to_string(),
        url: "https://example.com/collection".to_string(),
        folder: "Collection".to_string(),
        musics,
        last_updated: "now".to_string(),
        enable_updates: None,
    }
}

#[test]
fn trimmed_music_audio_style_training_input_uses_updated_identity() {
    let group = group("https://example.com/group", "Album");
    let mut track = music(&group, "Once", "Once.m4a", 0, 221_100);
    track.end_ms = 187_400;
    track.canonical_music_id = "source:https://example.com/Once:0:187400".to_string();
    let collection = collection_with_musics(vec![track.clone()]);

    let input = audio_style_training_input_from_trimmed_music(
        &PathBuf::from("C:/MusicRoot"),
        &collection,
        &track,
    )
    .expect("trimmed playable music should become a training input");

    assert_eq!(input.canonical_music_id, track.canonical_music_id);
    assert_eq!(input.start_ms, 0);
    assert_eq!(input.end_ms, 187_400);
    assert!(
        input.absolute_path.ends_with("Collection\\Once.m4a")
            || input.absolute_path.ends_with("Collection/Once.m4a")
    );
}

fn unit_vector(index: usize) -> Vec<f32> {
    let mut values = vec![0.0; 6];
    let len = values.len();
    values[index % len] = 1.0;
    values
}

fn normalized(values: &[f32]) -> Vec<f32> {
    let mean = values.iter().sum::<f32>() / values.len() as f32;
    let mut centered = values.iter().map(|value| value - mean).collect::<Vec<_>>();
    let norm = centered
        .iter()
        .map(|value| value * value)
        .sum::<f32>()
        .sqrt();
    if norm > 0.0 {
        for value in &mut centered {
            *value /= norm;
        }
    }
    centered
}

fn frame(source_end_ms: u32, bands: Vec<f32>) -> TailEvidenceFrame {
    TailEvidenceFrame {
        source_start_ms: source_end_ms.saturating_sub(1_000),
        source_end_ms,
        rms_db: -12.0,
        bands,
    }
}

fn quiet_frame(source_end_ms: u32, bands: Vec<f32>, rms_db: f32) -> TailEvidenceFrame {
    TailEvidenceFrame {
        source_start_ms: source_end_ms.saturating_sub(1_000),
        source_end_ms,
        rms_db,
        bands,
    }
}

fn signature(prefix_labels: &[usize], tail_labels: &[usize]) -> TailEvidenceSignature {
    let mut labels = tail_labels
        .iter()
        .rev()
        .chain(prefix_labels.iter().rev())
        .copied()
        .collect::<Vec<_>>();
    if labels.is_empty() {
        labels.push(0);
    }
    TailEvidenceSignature {
        frames: labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| frame(90_000 - index as u32 * 500, unit_vector(label)))
            .collect(),
        search_start_ms: 15_000,
        effective_end_ms: 90_000,
        window_ms: 1_000,
        hop_ms: 500,
    }
}

fn fuzzy_signature(prefix_labels: &[usize], tail_vectors: &[Vec<f32>]) -> TailEvidenceSignature {
    let mut frames = tail_vectors
        .iter()
        .rev()
        .cloned()
        .chain(prefix_labels.iter().rev().map(|label| unit_vector(*label)))
        .enumerate()
        .map(|(index, bands)| frame(90_000 - index as u32 * 500, bands))
        .collect::<Vec<_>>();
    if frames.is_empty() {
        frames.push(frame(90_000, unit_vector(0)));
    }
    TailEvidenceSignature {
        frames,
        search_start_ms: 15_000,
        effective_end_ms: 90_000,
        window_ms: 1_000,
        hop_ms: 500,
    }
}

fn signature_with_frames(frames: Vec<TailEvidenceFrame>) -> TailEvidenceSignature {
    TailEvidenceSignature {
        frames,
        search_start_ms: 15_000,
        effective_end_ms: 90_000,
        window_ms: 1_000,
        hop_ms: 500,
    }
}

fn repeated_tail(label: usize, frames: usize) -> Vec<usize> {
    std::iter::repeat_n(label, frames).collect()
}

fn candidate(name: &str, end_ms: u32) -> AudioTailTrimCandidate {
    AudioTailTrimCandidate {
        canonical_music_id: format!("music:{name}:0:{end_ms}"),
        url: format!("https://example.com/{name}"),
        path: format!("{name}.m4a"),
        file_path: PathBuf::from(format!("C:/Music/{name}.m4a")),
        start_ms: 0,
        end_ms,
    }
}

#[test]
fn tail_trim_scope_rejects_single_audio_chapter_group() {
    let album = group("https://example.com/group", "Album");
    let collection = collection_with_musics(vec![
        music(&album, "chapter-1", "album.m4a", 0, 90_000),
        music(&album, "chapter-2", "album.m4a", 90_000, 180_000),
        music(&album, "chapter-3", "album.m4a", 180_000, 270_000),
    ]);
    let candidates =
        super::collect_audio_tail_trim_candidates(&collection, &PathBuf::from("C:/Music"));

    assert_eq!(
        select_audio_tail_trim_scope(&collection, candidates, Some(&album.url)),
        None
    );
}

#[test]
fn tail_trim_scope_prefers_requested_group_over_parent_collection() {
    let focused_group = group("https://example.com/focused", "Focused");
    let other_group = group("https://example.com/other", "Other");
    let collection = collection_with_musics(vec![
        music(&focused_group, "a", "focused/a.m4a", 0, 90_000),
        music(&focused_group, "b", "focused/b.m4a", 0, 90_000),
        music(&focused_group, "c", "focused/c.m4a", 0, 90_000),
        music(&other_group, "d", "other/d.m4a", 0, 90_000),
        music(&other_group, "e", "other/e.m4a", 0, 90_000),
        music(&other_group, "f", "other/f.m4a", 0, 90_000),
    ]);
    let candidates =
        super::collect_audio_tail_trim_candidates(&collection, &PathBuf::from("C:/Music"));

    let scope = select_audio_tail_trim_scope(&collection, candidates, Some(&focused_group.url))
        .expect("multi-file group should be eligible");

    assert_eq!(scope.kind, AudioTailTrimScopeKind::Group);
    assert_eq!(scope.url, focused_group.url);
    assert_eq!(scope.candidates.len(), 3);
    assert_eq!(scope.skipped_collection_candidates, 3);
}

#[test]
fn tail_trim_scope_rejects_parent_collection_when_multiple_groups_exist() {
    let first_group = group("https://example.com/first", "First");
    let second_group = group("https://example.com/second", "Second");
    let collection = collection_with_musics(vec![
        music(&first_group, "a", "first/a.m4a", 0, 90_000),
        music(&first_group, "b", "first/b.m4a", 0, 90_000),
        music(&first_group, "c", "first/c.m4a", 0, 90_000),
        music(&second_group, "d", "second/d.m4a", 0, 90_000),
        music(&second_group, "e", "second/e.m4a", 0, 90_000),
        music(&second_group, "f", "second/f.m4a", 0, 90_000),
    ]);
    let candidates =
        super::collect_audio_tail_trim_candidates(&collection, &PathBuf::from("C:/Music"));

    assert_eq!(
        select_audio_tail_trim_scope(&collection, candidates, None),
        None
    );
}

#[test]
fn pending_audio_tail_trim_tasks_deduplicate_by_collection_scope() {
    let path = temp_pending_path("deduplicate");
    let first = request("https://example.com/list", "C:/Music/Old");
    let replacement = request("https://example.com/list", "C:/Music/New");
    let mut other = request("https://example.com/list", "C:/Music/Other");
    other.scope_group_url = Some("https://example.com/group".to_string());

    upsert_audio_tail_trim_pending_task_file_for_test(&path, &first)
        .expect("first pending task should persist");
    upsert_audio_tail_trim_pending_task_file_for_test(&path, &other)
        .expect("other pending task should persist");
    upsert_audio_tail_trim_pending_task_file_for_test(&path, &replacement)
        .expect("same collection should replace pending cargo");

    assert_eq!(
        read_audio_tail_trim_pending_task_file_for_test(&path)
            .expect("pending tail trim tasks should read"),
        vec![other, replacement]
    );
}

#[test]
fn completed_audio_tail_trim_task_is_removed_from_pending_store() {
    let path = temp_pending_path("remove-completed");
    let completed = request("https://example.com/list", "C:/Music/List");
    let retained = request("https://example.com/other", "C:/Music/Other");

    upsert_audio_tail_trim_pending_task_file_for_test(&path, &completed)
        .expect("completed pending task should persist");
    upsert_audio_tail_trim_pending_task_file_for_test(&path, &retained)
        .expect("retained pending task should persist");
    remove_audio_tail_trim_pending_task_from_file_for_test(&path, &completed)
        .expect("completed task should be removed");

    assert_eq!(
        read_audio_tail_trim_pending_task_file_for_test(&path)
            .expect("pending tail trim tasks should read"),
        vec![retained]
    );
}

#[test]
fn focus_music_moves_matching_candidate_to_front_without_reordering_others() {
    let mut candidates = vec![
        candidate("first", 90_000),
        candidate("second", 90_000),
        candidate("third", 90_000),
    ];
    let focus = AudioTailTrimFocusMusic {
        url: "https://example.com/third".to_string(),
        path: "third.m4a".to_string(),
        start_ms: 0,
        end_ms: 90_000,
    };

    assert!(prioritize_audio_tail_trim_focus_candidate(
        &mut candidates,
        Some(&focus),
    ));

    assert_eq!(candidates[0].path, "third.m4a");
    assert_eq!(candidates[1].path, "first.m4a");
    assert_eq!(candidates[2].path, "second.m4a");
}

#[test]
fn active_focus_selects_matching_candidate_from_remaining_queue() {
    let mut candidates = vec![
        candidate("first", 90_000),
        candidate("second", 90_000),
        candidate("third", 90_000),
    ];
    let focus = AudioTailTrimFocusMusic {
        url: "https://example.com/third".to_string(),
        path: "third.m4a".to_string(),
        start_ms: 0,
        end_ms: 90_000,
    };

    let selected = take_next_audio_tail_trim_candidate(&mut candidates, Some(&focus))
        .expect("focused candidate should be selected");

    assert_eq!(selected.path, "third.m4a");
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.path.as_str())
            .collect::<Vec<_>>(),
        vec!["first.m4a", "second.m4a"]
    );
}

#[test]
fn focus_plan_trims_only_focused_music_after_common_tail_evidence_exists() {
    let shared_tail = repeated_tail(1, 65);
    let candidates = vec![
        candidate("current", 90_000),
        candidate("second", 90_000),
        candidate("third", 90_000),
    ];
    let signatures = vec![
        signature(&[3, 4], &shared_tail),
        signature(&[4, 3], &shared_tail),
        signature(&[5, 3], &shared_tail),
    ];
    let focus = AudioTailTrimFocusMusic {
        url: "https://example.com/current".to_string(),
        path: "current.m4a".to_string(),
        start_ms: 0,
        end_ms: 90_000,
    };

    let (_evidence, plan) =
        build_audio_tail_trim_focus_plan(&candidates, &signatures, Some(&focus))
            .expect("focused track should be covered by shared tail evidence");

    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].url, "https://example.com/current");
    assert_eq!(plan[0].next_end_ms, 57_000);
}

#[test]
fn merging_collection_cargo_keeps_existing_focus_when_incoming_has_none() {
    let mut existing = request("https://example.com/list", "C:/Music/Old");
    existing.focus_music = Some(AudioTailTrimFocusMusic {
        url: "https://example.com/current".to_string(),
        path: "current.m4a".to_string(),
        start_ms: 0,
        end_ms: 90_000,
    });
    let incoming = request("https://example.com/list", "C:/Music/New");

    let merged = merge_audio_tail_trim_request(existing, incoming);

    assert_eq!(merged.save_root, PathBuf::from("C:/Music/New"));
    assert_eq!(
        merged.focus_music.as_ref().map(|focus| focus.path.as_str()),
        Some("current.m4a")
    );
}

#[test]
fn downloaded_leaf_tail_trim_requests_run_before_pending_restore_work() {
    assert_eq!(
        audio_tail_trim_queue_insert_index_for_test(
            &["pending_store", "pending_store"],
            "downloaded_leaf",
        ),
        0
    );
    assert_eq!(
        audio_tail_trim_queue_insert_index_for_test(
            &["downloaded_leaf", "pending_store"],
            "downloaded_leaf_foreground",
        ),
        0
    );
}

#[test]
fn downloaded_leaf_tail_trim_requests_require_active_rerun() {
    assert!(audio_tail_trim_source_requires_active_rerun_for_test(
        "downloaded_leaf"
    ));
    assert!(audio_tail_trim_source_requires_active_rerun_for_test(
        "downloaded_leaf_foreground"
    ));
    assert!(!audio_tail_trim_source_requires_active_rerun_for_test(
        "pending_store"
    ));
}

#[test]
fn only_foreground_downloaded_tail_trim_completion_opens_the_playable_gate() {
    assert!(!audio_tail_trim_source_completes_foreground_playable_gate_for_test("downloaded_leaf"));
    assert!(
        audio_tail_trim_source_completes_foreground_playable_gate_for_test(
            "downloaded_leaf_foreground"
        )
    );
    assert!(!audio_tail_trim_source_completes_foreground_playable_gate_for_test("pending_store"));
}

#[test]
fn foreground_tail_trim_completion_opens_playable_gate_independent_of_batch_rerun() {
    assert!(
        completed_audio_tail_trim_opens_foreground_playable_gate_for_test(
            "downloaded_leaf_foreground",
            true,
        )
    );
    assert!(
        !completed_audio_tail_trim_opens_foreground_playable_gate_for_test(
            "downloaded_leaf_foreground",
            false,
        )
    );
    assert!(
        !completed_audio_tail_trim_opens_foreground_playable_gate_for_test("downloaded_leaf", true,)
    );
}

#[test]
fn dominant_cluster_beats_tiny_longer_cluster() {
    let dominant_tail = repeated_tail(1, 65);
    let tiny_long_tail = repeated_tail(2, 90);
    let signatures = vec![
        signature(&[3, 4, 5], &dominant_tail),
        signature(&[4, 3, 5], &dominant_tail),
        signature(&[5, 4, 3], &dominant_tail),
        signature(&[3, 5, 4], &dominant_tail),
        signature(&[4, 5, 3], &dominant_tail),
        signature(&[5, 3, 4], &dominant_tail),
        signature(&[0, 3, 4], &tiny_long_tail),
        signature(&[4, 0, 3], &tiny_long_tail),
    ];

    let evidence =
        detect_common_tail_evidence(&signatures).expect("dominant family should be selected");

    assert_eq!(evidence.duration_ms, 33_000);
    assert_eq!(evidence.support, 6);
    assert_eq!(evidence.attached.len(), 6);
    assert!(evidence.density > 0.99);
}

#[test]
fn attached_duration_admits_shorter_but_valid_member() {
    let long_tail = repeated_tail(1, 65);
    let shorter_tail = repeated_tail(1, 63);
    let signatures = vec![
        signature(&[3, 4], &long_tail),
        signature(&[4, 3], &long_tail),
        signature(&[5, 3], &long_tail),
        signature(&[3, 5], &long_tail),
        signature(&[4, 5], &long_tail),
        signature(&[5, 4], &long_tail),
        signature(&[0, 2], &shorter_tail),
    ];

    let evidence =
        detect_common_tail_evidence(&signatures).expect("dominant family should be selected");
    let attached = evidence
        .attached
        .iter()
        .find(|attachment| attachment.index == 6)
        .expect("shorter member should attach to dominant family");

    assert_eq!(evidence.duration_ms, 33_000);
    assert_eq!(attached.duration_ms, 32_000);
}

#[test]
fn no_cluster_when_only_small_sparse_group_exists() {
    let shared_tail = repeated_tail(1, 40);
    let signatures = vec![
        signature(&[3, 4], &shared_tail),
        signature(&[4, 3], &shared_tail),
        signature(&[0, 1], &repeated_tail(2, 40)),
        signature(&[1, 0], &repeated_tail(3, 40)),
        signature(&[2, 0], &repeated_tail(4, 40)),
        signature(&[0, 2], &repeated_tail(5, 40)),
    ];

    assert_eq!(detect_common_tail_evidence(&signatures), None);
}

#[test]
fn reverse_matching_tolerates_fuzzy_spectral_variation() {
    let base = normalized(&[1.0, 2.0, 5.0, 3.0, 2.0, 1.0]);
    let near = normalized(&[1.1, 1.9, 5.1, 3.0, 1.9, 1.1]);
    let near_second = normalized(&[0.9, 2.1, 4.9, 3.1, 2.0, 1.0]);
    let far = normalized(&[5.0, 1.0, 1.0, 1.0, 4.0, 5.0]);
    let tail_a = std::iter::repeat_n(base.clone(), 30).collect::<Vec<_>>();
    let tail_b = std::iter::repeat_n(near, 30).collect::<Vec<_>>();
    let tail_c = std::iter::repeat_n(near_second, 30).collect::<Vec<_>>();
    let tail_d = std::iter::repeat_n(far, 30).collect::<Vec<_>>();
    let signatures = vec![
        fuzzy_signature(&[3, 4], &tail_a),
        fuzzy_signature(&[4, 3], &tail_b),
        fuzzy_signature(&[5, 3], &tail_c),
        fuzzy_signature(&[3, 5], &tail_d),
    ];

    let evidence =
        detect_common_tail_evidence(&signatures).expect("near spectral tails should match");

    assert_eq!(evidence.support, 3);
    assert_eq!(evidence.duration_ms, 16_000);
    assert_eq!(evidence.attached.len(), 3);
}

#[test]
fn trim_plan_uses_per_track_attached_duration_and_respects_safe_remaining_range() {
    let long_tail = repeated_tail(1, 65);
    let shorter_tail = repeated_tail(1, 63);
    let signatures = vec![
        signature(&[3, 4], &long_tail),
        signature(&[4, 3], &long_tail),
        signature(&[5, 3], &long_tail),
        signature(&[3, 5], &long_tail),
        signature(&[4, 5], &long_tail),
        signature(&[5, 4], &long_tail),
        signature(&[0, 2], &shorter_tail),
    ];
    let candidates = vec![
        candidate("first", 90_000),
        candidate("second", 90_000),
        candidate("third", 90_000),
        candidate("fourth", 90_000),
        candidate("fifth", 90_000),
        candidate("too-short", 45_000),
        candidate("shorter-attached", 90_000),
    ];
    let evidence = resolve_audio_tail_trim_evidence(&signatures)
        .expect("full collection evidence should own commit duration")
        .evidence;

    let plan = build_audio_tail_trim_plan(&candidates, &signatures, &evidence);

    assert_eq!(plan.len(), 6);
    assert_eq!(plan[0].url, "https://example.com/first");
    assert_eq!(plan[0].next_end_ms, 57_000);
    assert!(
        plan.iter()
            .all(|trim| trim.url != "https://example.com/too-short")
    );
    let shorter = plan
        .iter()
        .find(|trim| trim.url == "https://example.com/shorter-attached")
        .expect("shorter attached tail should be trimmed with its own duration");
    assert_eq!(shorter.next_end_ms, 58_000);
}

#[test]
fn trim_plan_refines_common_tail_start_to_nearest_quiet_boundary() {
    let tail = repeated_tail(1, 65);
    let mut signatures = vec![
        signature(&[3, 4], &tail),
        signature(&[4, 3], &tail),
        signature(&[5, 3], &tail),
        signature(&[3, 5], &tail),
        signature(&[4, 5], &tail),
    ];
    signatures.insert(
        0,
        signature_with_frames(
            (0..65)
                .map(|index| {
                    let end_ms = 90_000 - index * 500;
                    quiet_frame(end_ms, unit_vector(1), -12.0)
                })
                .chain([
                    quiet_frame(56_500, unit_vector(3), -50.0),
                    quiet_frame(56_000, unit_vector(4), -18.0),
                ])
                .collect(),
        ),
    );
    let mut candidates = vec![
        candidate("focused", 90_000),
        candidate("first", 90_000),
        candidate("second", 90_000),
        candidate("third", 90_000),
        candidate("fourth", 90_000),
        candidate("fifth", 90_000),
    ];
    candidates[0].canonical_music_id = "music:focused:0:90000".to_string();
    let evidence = resolve_audio_tail_trim_evidence(&signatures)
        .expect("full collection evidence should own commit duration")
        .evidence;

    let plan = build_audio_tail_trim_plan(&candidates, &signatures, &evidence);

    let focused = plan
        .iter()
        .find(|trim| trim.url == "https://example.com/focused")
        .expect("focused member should be trimmed");
    assert_eq!(focused.next_end_ms, 56_500);
}

#[test]
fn trim_plan_moves_edge_quiet_window_before_tail_reentry() {
    let tail = repeated_tail(1, 65);
    let mut signatures = vec![
        signature(&[3, 4], &tail),
        signature(&[4, 3], &tail),
        signature(&[5, 3], &tail),
        signature(&[3, 5], &tail),
        signature(&[4, 5], &tail),
    ];
    signatures.insert(
        0,
        signature_with_frames(
            (0..65)
                .map(|index| {
                    let end_ms = 90_000 - index * 500;
                    quiet_frame(end_ms, unit_vector(1), -12.0)
                })
                .chain([
                    quiet_frame(56_500, unit_vector(3), -45.0),
                    quiet_frame(56_000, unit_vector(4), -18.0),
                ])
                .into_iter()
                .collect(),
        ),
    );
    let mut candidates = vec![
        candidate("focused", 90_000),
        candidate("first", 90_000),
        candidate("second", 90_000),
        candidate("third", 90_000),
        candidate("fourth", 90_000),
        candidate("fifth", 90_000),
    ];
    candidates[0].canonical_music_id = "music:focused:0:90000".to_string();
    let evidence = resolve_audio_tail_trim_evidence(&signatures)
        .expect("full collection evidence should own commit duration")
        .evidence;

    let plan = build_audio_tail_trim_plan(&candidates, &signatures, &evidence);

    let focused = plan
        .iter()
        .find(|trim| trim.url == "https://example.com/focused")
        .expect("focused member should be trimmed");
    assert_eq!(focused.next_end_ms, 55_500);
}

fn synthetic_benchmark_collection(
    track_count: usize,
    frames_per_track: usize,
) -> (
    Vec<AudioTailTrimCandidate>,
    Vec<TailEvidenceSignature>,
    AudioTailTrimFocusMusic,
) {
    const BANDS: usize = 24;
    const SHARED_TAIL_FRAMES: usize = 65;

    let mut base_tail = Vec::with_capacity(SHARED_TAIL_FRAMES);
    for frame_idx in 0..SHARED_TAIL_FRAMES {
        let mut raw = vec![0.0_f32; BANDS];
        for (band_idx, slot) in raw.iter_mut().enumerate() {
            let phase = (frame_idx * 7 + band_idx * 13) as f32 * 0.17;
            *slot = phase.sin() + 0.5 * (phase * 0.31).cos();
        }
        base_tail.push(normalized(&raw));
    }

    let mut candidates = Vec::with_capacity(track_count);
    let mut signatures = Vec::with_capacity(track_count);
    for track_idx in 0..track_count {
        let name = format!("track-{track_idx:03}");
        candidates.push(candidate(&name, 180_000));

        let shares_tail = track_idx % 5 != 4;
        let mut frames = Vec::with_capacity(frames_per_track);
        for rev_idx in 0..frames_per_track {
            let end_ms = 180_000 - rev_idx as u32 * 500;
            let bands = if shares_tail && rev_idx < SHARED_TAIL_FRAMES {
                let mut v = base_tail[rev_idx].clone();
                let jitter = ((track_idx % 7) as f32 - 3.0) * 0.01;
                v[rev_idx % BANDS] += jitter;
                normalized(&v)
            } else {
                let mut raw = vec![0.0_f32; BANDS];
                for (band_idx, slot) in raw.iter_mut().enumerate() {
                    let seed = ((track_idx + 1) * 97 + (rev_idx + 1) * 31 + band_idx * 17) as f32;
                    *slot = (seed * 0.13).sin() + (seed * 0.29).cos();
                }
                normalized(&raw)
            };
            frames.push(frame(end_ms, bands));
        }

        signatures.push(TailEvidenceSignature {
            frames,
            search_start_ms: 105_000,
            effective_end_ms: 180_000,
            window_ms: 1_000,
            hop_ms: 500,
        });
    }

    let focus = AudioTailTrimFocusMusic {
        url: candidates[0].url.clone(),
        path: candidates[0].path.clone(),
        start_ms: candidates[0].start_ms,
        end_ms: candidates[0].end_ms,
    };

    (candidates, signatures, focus)
}

#[test]
fn benchmark_simulated_focus_scan() {
    for &track_count in &[100_usize, 300_usize] {
        let (candidates, signatures, focus) = synthetic_benchmark_collection(track_count, 150);
        let start = std::time::Instant::now();
        let mut state = IncrementalAudioTailTrimState::new();
        let mut applied_trim_keys = HashSet::new();
        let mut absorbed_focus = Some(focus.clone());
        let mut focus_hits = 0_usize;

        for (cand, sig) in candidates.into_iter().zip(signatures.into_iter()) {
            state.push_candidate(cand, sig);
            let active_focus = absorbed_focus.clone().or_else(|| Some(focus.clone()));
            if let Some((_resolved, focus_plan)) =
                state.evaluate_focus_plan(active_focus.as_ref(), &applied_trim_keys)
            {
                let focus_plan =
                    filter_unapplied_audio_tail_trim_plan(focus_plan, &applied_trim_keys);
                if !focus_plan.is_empty() {
                    focus_hits += 1;
                    applied_trim_keys.extend(focus_plan.iter().map(audio_tail_trim_key));
                    clear_applied_absorbed_focus(&mut absorbed_focus, &applied_trim_keys);
                }
            }
        }
        let final_evidence = state.resolve_final_evidence();
        let elapsed = start.elapsed();

        assert!(final_evidence.is_some());
        assert_eq!(focus_hits, 1);
        assert_eq!(state.focus_clustering_calls, 1);
        assert!(
            state.suffix_match_calls <= track_count * (track_count - 1) / 2,
            "suffix_match_calls={} exceeded N*(N-1)/2={}",
            state.suffix_match_calls,
            track_count * (track_count - 1) / 2
        );
        println!(
            "POSTFIX N={track_count} frames=150 elapsed_ms={:.2} suffix_match_calls={} focus_clustering_calls={} focus_hits={focus_hits}",
            elapsed.as_secs_f64() * 1000.0,
            state.suffix_match_calls,
            state.focus_clustering_calls
        );
    }
}

#[test]
fn incremental_matching_matches_batch_detection_across_synthetic_collections() {
    fn next_u64(seed: &mut u64) -> u64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *seed
    }

    let mut seed = 0x51a5_1c00_u64;
    for case in 0..8 {
        let track_count = 6 + (case % 5) * 4;
        let has_common_tail = case % 3 != 2;
        let has_secondary_cluster = case % 2 == 0;
        let mut candidates = Vec::with_capacity(track_count);
        let mut signatures = Vec::with_capacity(track_count);
        let primary_tail = repeated_tail(1, 50 + (case % 3) * 8);
        let shorter_tail = repeated_tail(1, 46 + (case % 3) * 8);
        let secondary_tail = repeated_tail(2, 65);

        for i in 0..track_count {
            candidates.push(candidate(&format!("case-{case}-track-{i}"), 120_000));
            let r = (next_u64(&mut seed) % 100) as usize;
            let prefix = vec![
                (next_u64(&mut seed) % 6) as usize,
                (next_u64(&mut seed) % 6) as usize,
                (next_u64(&mut seed) % 6) as usize,
            ];
            let sig = if !has_common_tail {
                let unique = repeated_tail((i % 5) + 1, 20 + (r % 15));
                signature(&prefix, &unique)
            } else if i < (track_count * 2) / 3 {
                signature(&prefix, &primary_tail)
            } else if i == (track_count * 2) / 3 {
                signature(&prefix, &shorter_tail)
            } else if has_secondary_cluster && r < 50 {
                signature(&prefix, &secondary_tail)
            } else {
                let noise = (0..40)
                    .map(|_| (next_u64(&mut seed) % 6) as usize)
                    .collect::<Vec<_>>();
                signature(&prefix, &noise)
            };
            signatures.push(sig);
        }

        let mut state = IncrementalAudioTailTrimState::new();
        for (cand, sig) in candidates.iter().cloned().zip(signatures.iter().cloned()) {
            state.push_candidate(cand, sig);
        }

        assert_eq!(
            state.suffix_match_calls,
            track_count * (track_count - 1) / 2
        );

        let mut incremental_pairs = state.pair_matches.clone();
        incremental_pairs.sort_by_key(|p| (p.left_index, p.right_index));
        let mut batch_pairs = build_pair_tail_matches(&signatures, TAIL_SIMILARITY_THRESHOLD);
        batch_pairs.sort_by_key(|p| (p.left_index, p.right_index));
        assert_eq!(
            incremental_pairs, batch_pairs,
            "pair matches diverged on case {case}"
        );

        let incremental_evidence = state.resolve_final_evidence();
        let batch_evidence = resolve_audio_tail_trim_evidence(&signatures);
        assert_eq!(
            incremental_evidence, batch_evidence,
            "resolved evidence diverged on case {case}"
        );
    }
}

#[test]
fn indexed_clustering_matches_reference_dense_core_and_attachments() {
    // Construct a graph with:
    // - Nodes 0..6 forming a dense core (6-clique minus 1 edge) at 30_000ms
    // - Nodes 6, 7 connected sparsely to the core (triggering multi-round synchronous pruning)
    // - Node 8 connected to 5 of the 6 core members at 25_000ms (should attach at 25_000ms)
    // - Nodes 9..12 forming a smaller disconnected component
    let candidate_count = 12;
    let mut pair_matches = Vec::new();
    let mut push_pair = |left: usize, right: usize, duration_ms: u32| {
        pair_matches.push(PairTailMatch {
            left_index: left.min(right),
            right_index: left.max(right),
            duration_ms,
            matched_frames: 60,
            visited_frames: 60,
            median_similarity: 0.95,
        });
    };

    for i in 0..6 {
        for j in (i + 1)..6 {
            if !(i == 0 && j == 1) {
                push_pair(i, j, 30_000);
            }
        }
    }
    // Sparse bridge nodes that should peel off in synchronous rounds:
    // Node 6 has edges to 0, 1, 7 (deg 3); Node 7 has edges to 2, 6 (deg 2).
    // With 8 nodes, min_degree = max(2, ceil(7 * 0.5)) = 4 -> both 6 and 7 peel off.
    push_pair(6, 0, 30_000);
    push_pair(6, 1, 30_000);
    push_pair(6, 7, 30_000);
    push_pair(7, 2, 30_000);

    // Non-member node 8 linked to 5 of 6 core nodes at 25_000ms (attaches at 25_000ms)
    for core_node in 0..5 {
        push_pair(core_node, 8, 25_000);
    }

    // Separate small component 9, 10, 11 at 30_000ms (below base min size 5)
    push_pair(9, 10, 30_000);
    push_pair(10, 11, 30_000);
    push_pair(9, 11, 30_000);

    let dominant = select_dominant_tail_cluster(&pair_matches, candidate_count)
        .expect("dominant core should be selected");
    assert_eq!(dominant.duration_ms, 30_000);
    assert_eq!(dominant.members, vec![0, 1, 2, 3, 4, 5]);
    assert_eq!(dominant.internal_edges, 14);
    let expected_density = 14.0_f32 / 15.0_f32;
    assert!((dominant.density - expected_density).abs() < 1e-6);

    // Verify synchronous multi-round peeling matches reference formula
    let mut ref_nodes = vec![0, 1, 2, 3, 4, 5, 6, 7];
    let edge_set: HashSet<(usize, usize)> = pair_matches
        .iter()
        .filter(|p| p.duration_ms >= 30_000)
        .map(|p| (p.left_index.min(p.right_index), p.left_index.max(p.right_index)))
        .collect();
    loop {
        let min_degree = 2_usize.max(
            ((ref_nodes.len().saturating_sub(1) as f32) * TAIL_CLUSTER_MIN_DEGREE_FRACTION).ceil()
                as usize,
        );
        let next = ref_nodes
            .iter()
            .copied()
            .filter(|&u| {
                ref_nodes
                    .iter()
                    .filter(|&&v| v != u && edge_set.contains(&(u.min(v), u.max(v))))
                    .count()
                    >= min_degree
            })
            .collect::<Vec<_>>();
        if next.len() == ref_nodes.len() {
            break;
        }
        ref_nodes = next;
    }
    assert_eq!(dominant.members, ref_nodes);

    let attachments = build_tail_attachments(&pair_matches, candidate_count, &dominant);
    assert_eq!(attachments.len(), 7);
    for core_node in 0..6 {
        assert_eq!(attachments[core_node].index, core_node);
        assert_eq!(attachments[core_node].duration_ms, 30_000);
    }
    assert_eq!(attachments[6].index, 8);
    assert_eq!(attachments[6].duration_ms, 25_000);
}

#[test]
fn focus_clustering_skips_when_absent_undecoded_or_applied_and_resumes_on_new_coalesced_focus() {
    let shared_tail = repeated_tail(1, 65);
    let candidates = (0..10)
        .map(|i| candidate(&format!("track-{i}"), 90_000))
        .collect::<Vec<_>>();
    let signatures = (0..10)
        .map(|i| signature(&[(i % 4) + 2, ((i + 1) % 4) + 2], &shared_tail))
        .collect::<Vec<_>>();

    let focus_a = AudioTailTrimFocusMusic {
        url: candidates[0].url.clone(),
        path: candidates[0].path.clone(),
        start_ms: candidates[0].start_ms,
        end_ms: candidates[0].end_ms,
    };
    let focus_b = AudioTailTrimFocusMusic {
        url: candidates[5].url.clone(),
        path: candidates[5].path.clone(),
        start_ms: candidates[5].start_ms,
        end_ms: candidates[5].end_ms,
    };

    let mut state = IncrementalAudioTailTrimState::new();
    let mut applied_trim_keys = HashSet::new();
    let mut absorbed_focus = None::<AudioTailTrimFocusMusic>;

    // 1. Absent focus -> never evaluates focus clustering
    assert!(!should_evaluate_audio_tail_trim_focus(
        &state.candidates,
        None,
        &applied_trim_keys,
    ));

    // 2. Focus not yet decoded -> never evaluates focus clustering
    assert!(!should_evaluate_audio_tail_trim_focus(
        &state.candidates,
        Some(&focus_a),
        &applied_trim_keys,
    ));

    // Push tracks 0, 1, 2 with focus_a active
    for i in 0..3 {
        state.push_candidate(candidates[i].clone(), signatures[i].clone());
        let active_focus = absorbed_focus.clone().or_else(|| Some(focus_a.clone()));
        if let Some((_resolved, focus_plan)) =
            state.evaluate_focus_plan(active_focus.as_ref(), &applied_trim_keys)
        {
            let focus_plan = filter_unapplied_audio_tail_trim_plan(focus_plan, &applied_trim_keys);
            assert_eq!(focus_plan.len(), 1);
            assert_eq!(focus_plan[0].url, focus_a.url);
            applied_trim_keys.extend(focus_plan.iter().map(audio_tail_trim_key));
            clear_applied_absorbed_focus(&mut absorbed_focus, &applied_trim_keys);
        }
    }
    assert_eq!(state.focus_clustering_calls, 1);
    assert!(applied_trim_keys.contains(&focus_a.trim_key()));

    // 3. Post-focus loop iterations (tracks 3, 4) -> ZERO focus clustering calls
    for i in 3..5 {
        state.push_candidate(candidates[i].clone(), signatures[i].clone());
        let active_focus = absorbed_focus.clone().or_else(|| Some(focus_a.clone()));
        assert!(
            state
                .evaluate_focus_plan(active_focus.as_ref(), &applied_trim_keys)
                .is_none()
        );
    }
    assert_eq!(
        state.focus_clustering_calls, 1,
        "post-focus iterations must perform zero focus clustering calls"
    );

    // 4. New coalesced focus_b arrives before track 5 is decoded -> skipped while undecoded
    assert!(!should_evaluate_audio_tail_trim_focus(
        &state.candidates,
        Some(&focus_b),
        &applied_trim_keys,
    ));
    absorbed_focus = Some(focus_b.clone());
    state.push_candidate(candidates[5].clone(), signatures[5].clone());
    let active_focus = absorbed_focus.clone().or_else(|| Some(focus_a.clone()));
    let (_resolved, focus_plan) = state
        .evaluate_focus_plan(active_focus.as_ref(), &applied_trim_keys)
        .expect("new coalesced focus should resume focus clustering");
    assert_eq!(focus_plan.len(), 1);
    assert_eq!(focus_plan[0].url, focus_b.url);
    assert_eq!(state.focus_clustering_calls, 2);

    applied_trim_keys.extend(focus_plan.iter().map(audio_tail_trim_key));
    clear_applied_absorbed_focus(&mut absorbed_focus, &applied_trim_keys);
    assert_eq!(
        absorbed_focus, None,
        "absorbed_focus should be cleared after its trim applies"
    );

    // 5. Remaining tracks (6..10) -> ZERO additional focus clustering calls
    for i in 6..10 {
        state.push_candidate(candidates[i].clone(), signatures[i].clone());
        let active_focus = absorbed_focus.clone().or_else(|| Some(focus_a.clone()));
        assert!(
            state
                .evaluate_focus_plan(active_focus.as_ref(), &applied_trim_keys)
                .is_none()
        );
    }
    assert_eq!(state.focus_clustering_calls, 2);
    assert_eq!(state.suffix_match_calls, 10 * 9 / 2);
}

#[test]
fn incremental_matching_and_clustering_runs_on_spawn_blocking_thread() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime should initialize");

    let shared_tail = repeated_tail(1, 65);
    let candidates = (0..5)
        .map(|i| candidate(&format!("blocking-{i}"), 90_000))
        .collect::<Vec<_>>();
    let signatures = (0..5)
        .map(|i| signature(&[(i % 3) + 2, ((i + 1) % 3) + 2], &shared_tail))
        .collect::<Vec<_>>();
    let expected = resolve_audio_tail_trim_evidence(&signatures);

    runtime.block_on(async move {
        let async_thread = std::thread::current().id();
        let mut state = IncrementalAudioTailTrimState::new();
        for (cand, sig) in candidates.into_iter().zip(signatures.into_iter()) {
            let (next_state, blocking_thread) = tokio::task::spawn_blocking(move || {
                state.push_candidate(cand, sig);
                (state, std::thread::current().id())
            })
            .await
            .expect("spawn_blocking task should succeed");
            assert_ne!(blocking_thread, async_thread);
            state = next_state;
        }
        let (resolved, blocking_thread) = tokio::task::spawn_blocking(move || {
            let resolved = state.resolve_final_evidence();
            (resolved, std::thread::current().id())
        })
        .await
        .expect("final resolution spawn_blocking task should succeed");
        assert_ne!(blocking_thread, async_thread);
        assert_eq!(resolved, expected);
    });
}
