use ratatui::{Terminal, backend::TestBackend};
use std::{fs, path::Path, process::Command};

use super::*;
use crate::workspace::Input;

fn fixture(text: &str) -> (tempfile::TempDir, PathBuf, Workspace) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.txt");
    fs::write(&path, text).unwrap();
    let path = path.canonicalize().unwrap();
    let workspace = Workspace::open(&path).unwrap();
    (directory, path, workspace)
}

fn keys(workspace: &mut Workspace, sequence: &str) {
    for key in sequence.chars() {
        workspace.handle(Input::Char(key));
    }
}

fn dwell(workspace: &mut Workspace, now: Instant) {
    assert_eq!(
        workspace.tick_coverage(now),
        CoverageTick::Wait(now + DWELL)
    );
    assert_eq!(workspace.tick_coverage(now + DWELL), CoverageTick::Changed);
}

async fn scan(workspace: &mut Workspace, now: Instant) {
    let request = workspace.next_coverage_scan(now).0.expect("scan scheduled");
    workspace.finish_coverage_scan(request.run().await, now);
}

fn counts(set: &Coverage) -> (usize, usize, usize, usize) {
    let progress = set.progress();
    (
        progress.seen,
        progress.total,
        progress.visited_files,
        progress.total_files,
    )
}

#[test]
fn requires_movement_and_counts_only_the_deliberate_destination() {
    let (_directory, _, mut workspace) = fixture(&"line text\n".repeat(80));
    let now = Instant::now();
    workspace.layout_panes(80, 14);
    assert!(workspace.coverage_file(workspace.active_pane()).is_none());
    workspace.coverage_command(CoverageCommand::File);
    assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
    assert_eq!(workspace.tick_coverage(now + DWELL), CoverageTick::Idle);

    keys(&mut workspace, "G");
    workspace.layout_panes(80, 14);
    dwell(&mut workspace, now + 2 * DWELL);
    let file = workspace.coverage_file(workspace.active_pane()).unwrap();
    assert_eq!(file.counts(), (5, 81));
    assert!(file.seen(80));
    assert!(!file.seen(40));
    assert!(!file.seen(0));
}

#[test]
fn shading_toggle_is_not_a_visit_or_a_persistent_change() {
    let (_directory, path, mut workspace) = fixture("one\ntwo\nthree");
    keys(&mut workspace, " xs");
    assert_eq!(
        workspace.take_feedback(),
        "No active exploration; use Space xx"
    );
    assert!(!workspace.show_coverage_shading());

    workspace.coverage_command(CoverageCommand::File);
    assert!(!workspace.show_coverage_shading());
    workspace.layout_panes(80, 14);
    let id = workspace.active_coverage().unwrap().id;
    let dirty = workspace.explorations.dirty.clone();
    keys(&mut workspace, "j");
    workspace.layout_panes(80, 14);
    let now = Instant::now();
    assert_eq!(
        workspace.tick_coverage(now),
        CoverageTick::Wait(now + DWELL)
    );

    // The display action itself does not touch the dwell or visit state.
    workspace.coverage_command(CoverageCommand::ToggleShading);
    assert!(workspace.show_coverage_shading());
    assert!(workspace.take_feedback().is_empty());
    assert_eq!(
        workspace.coverage_status().as_deref(),
        Some("Seen 0/3 lines")
    );
    assert_eq!(workspace.explorations.dirty, dirty);
    assert_eq!(
        workspace.tick_coverage(now),
        CoverageTick::Wait(now + DWELL)
    );

    workspace.handle(Input::Char(':'));
    keys(&mut workspace, "coverage show");
    workspace.handle(Input::Enter);
    assert!(workspace.take_feedback().is_empty());
    assert!(!workspace.show_coverage_shading());
    assert_eq!(
        workspace.coverage_status().as_deref(),
        Some("Seen 0/3 lines")
    );

    keys(&mut workspace, " xs");
    assert!(workspace.show_coverage_shading());
    let mut saved = CoverageState::default();
    workspace.take_coverage_changes().apply(&mut saved);
    let mut restored = Workspace::open(&path).unwrap();
    restored.restore_coverage_state(saved);
    restored.resume_coverage(id);
    assert!(restored.coverage_status().is_some());
    assert!(!restored.show_coverage_shading());
}

#[test]
fn suspended_set_preserves_untouched_lines_not_inserted_copies() {
    let (_directory, _, mut workspace) = fixture("same\nsame\nthird\nfourth\nfifth\n");
    workspace.coverage_command(CoverageCommand::File);
    workspace.coverage_command(CoverageCommand::Mark(true));
    workspace.coverage_command(CoverageCommand::File);
    workspace.handle(Input::Char('i'));
    workspace.handle(Input::Paste("same\n".into()));
    workspace.handle(Input::Escape);
    keys(&mut workspace, "3Gx");
    workspace.coverage_command(CoverageCommand::Previous);
    let file = workspace.coverage_file(workspace.active_pane()).unwrap();
    assert_eq!(file.counts(), (5, 7));
    assert!(!file.seen(0)); // inserted copy
    assert!(file.seen(1)); // original
    assert!(!file.seen(2)); // edited
    assert!((3..7).all(|line| file.seen(line)));
    workspace.coverage_command(CoverageCommand::Previous);
    assert_eq!(workspace.coverage_status().unwrap(), "Seen 0/7 lines");
}

#[tokio::test]
async fn explicit_set_status_tracks_pending_scans_dirty_edits_and_empty_sets() {
    let (_directory, path, mut workspace) = fixture("one\ntwo");
    let root = path.parent().unwrap();
    let other = root.join("other.txt");
    fs::write(&other, "three\nfour\nfive").unwrap();
    workspace.start_coverage(root.into(), Scope::Files, vec![path.clone(), other]);

    // While the scan is pending, only the loaded file counts, but this
    // remains an explicit file set rather than a single-file exploration.
    workspace.coverage_command(CoverageCommand::Status);
    assert_eq!(
        workspace.take_feedback(),
        "Exploration: Seen 0/2 lines · 0/1 files visited"
    );
    scan(&mut workspace, Instant::now()).await;
    workspace.coverage_command(CoverageCommand::Mark(true));
    assert_eq!(workspace.take_feedback(), "Marked visited");
    let progress = workspace.exploration_progress().unwrap();
    assert!(matches!(progress.unit, ProgressUnit::Lines));
    assert_eq!(progress.percent(), 40);

    keys(&mut workspace, "x");
    workspace.coverage_command(CoverageCommand::Status);
    assert_eq!(
        workspace.take_feedback(),
        "Exploration: Seen 1/5 lines · 1/2 files visited"
    );

    workspace.exclude_coverage(root.to_owned());
    workspace.coverage_command(CoverageCommand::Status);
    assert_eq!(
        workspace.take_feedback(),
        "Exploration: Seen 0/0 lines · 0/0 files visited"
    );
    assert_eq!(workspace.exploration_progress().unwrap().percent(), 0);
    assert!(workspace.coverage_feedback_stale(COMPLETE_FEEDBACK));
}

#[test]
fn unloaded_and_persisted_files_keep_visits_only_on_a_digest_match() {
    let (_directory, path, mut workspace) = fixture("first\nsecond\nthird");
    workspace.coverage_command(CoverageCommand::File);
    workspace.coverage_command(CoverageCommand::Mark(true));
    assert_eq!(workspace.message, "Exploration complete: 100% visited");
    let id = workspace.active_coverage().unwrap().id;
    let doc_id = workspace.active_document_id();
    let doc = Document::open(&path).unwrap();
    workspace.park_coverage(doc_id, &doc);
    assert_eq!(counts(workspace.active_coverage().unwrap()), (3, 3, 1, 1));
    let mut state = CoverageState::default();
    workspace.take_coverage_changes().apply(&mut state);
    let bytes = serde_json::to_vec(&state).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("second"));

    let mut restored = Workspace::open(&path).unwrap();
    restored.restore_coverage_state(serde_json::from_slice(&bytes).unwrap());
    assert!(restored.active_coverage().is_none());
    restored.resume_coverage(id);
    assert_eq!(counts(restored.active_coverage().unwrap()), (3, 3, 1, 1));

    fs::write(&path, "first\nchanged\nthird").unwrap();
    let mut changed = Workspace::open(&path).unwrap();
    changed.restore_coverage_state(serde_json::from_slice(&bytes).unwrap());
    changed.resume_coverage(id);
    assert_eq!(counts(changed.active_coverage().unwrap()), (0, 3, 0, 1));
}

#[test]
fn prompt_focus_and_manual_unvisit_fence_an_armed_timer() {
    let (_directory, _, mut workspace) = fixture(&"short\n".repeat(80));
    workspace.coverage_command(CoverageCommand::File);
    workspace.layout_panes(80, 3);
    let now = Instant::now();
    keys(&mut workspace, "j");
    assert_eq!(
        workspace.tick_coverage(now),
        CoverageTick::Wait(now + DWELL)
    );
    keys(&mut workspace, ":");
    assert_eq!(workspace.tick_coverage(now + DWELL), CoverageTick::Idle);
    workspace.handle(Input::Control('c'));
    assert_eq!(workspace.tick_coverage(now + 2 * DWELL), CoverageTick::Idle);
    keys(&mut workspace, "k");
    assert!(matches!(
        workspace.tick_coverage(now + 2 * DWELL),
        CoverageTick::Wait(_)
    ));
    workspace.coverage_command(CoverageCommand::Mark(false));
    assert_eq!(workspace.tick_coverage(now + 3 * DWELL), CoverageTick::Idle);
    keys(&mut workspace, "j");
    dwell(&mut workspace, now + 3 * DWELL);
    let file = workspace.coverage_file(workspace.active_pane()).unwrap();
    assert!(file.seen(1));
    assert!(!file.seen(3));
}

fn start_search(workspace: &mut Workspace) -> crate::workspace::SearchRequest {
    workspace.coverage_command(CoverageCommand::File);
    workspace.layout_panes(80, 14);
    keys(workspace, "/");
    let Some(Effect::Search(scan)) = workspace.handle(Input::Paste("wor".into())) else {
        panic!("expected a search preview scan");
    };
    scan
}

#[test]
fn canceling_a_previewed_search_is_not_a_coverage_move() {
    use crate::workspace::SearchWorker;

    for (with_keymaps, escape_to_normal) in [(false, false), (false, true), (true, true)] {
        let (_directory, _, mut workspace) = fixture("hello\nworld\nthird\nfourth\nfifth");
        let request = start_search(&mut workspace);
        let mut worker = SearchWorker::default();
        let now = Instant::now();
        workspace.track_coverage_jump(|w| w.finish_search(worker.run(request)));
        assert_eq!(workspace.cursor_line(), 1);
        assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
        if escape_to_normal {
            workspace.handle(Input::Escape);
        }
        if with_keymaps {
            keys(&mut workspace, "sk");
            assert!(
                workspace
                    .picker()
                    .is_some_and(crate::workspace::Picker::is_keymaps)
            );
            workspace.handle(Input::Control('c'));
        }
        workspace.handle(if escape_to_normal {
            Input::Escape
        } else {
            Input::Control('c')
        });
        assert!(workspace.prompt().is_none());
        assert_eq!(workspace.cursor_line(), 0);
        assert_eq!(workspace.tick_coverage(now + DWELL), CoverageTick::Idle);
        assert_eq!(
            workspace.coverage_status().as_deref(),
            Some("Seen 0/5 lines")
        );
    }
}

#[test]
fn accepting_search_counts_the_jump_from_its_origin_with_or_without_a_preview() {
    use crate::workspace::SearchWorker;

    for preview_ready in [true, false] {
        let (_directory, _, mut workspace) =
            fixture("hello\n\n\n\n\n\nworld\nthird\nfourth\nfifth");
        let request = start_search(&mut workspace);
        let mut worker = SearchWorker::default();
        let now = Instant::now();
        if preview_ready {
            workspace.track_coverage_jump(|w| w.finish_search(worker.run(request)));
            assert_eq!(workspace.cursor_line(), 6);
            assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
            assert!(workspace.handle(Input::Enter).is_none());
        } else {
            let new_request = workspace.handle(Input::Enter);
            assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
            let request = match new_request {
                Some(Effect::Search(new_request)) => new_request,
                None => request, // Enter submitted the scan already in flight.
                _ => panic!("expected a search submission"),
            };
            workspace.track_coverage_jump(|w| w.finish_search(worker.run(request)));
        }
        assert!(workspace.prompt().is_none());
        assert_eq!(workspace.cursor_line(), 6);
        workspace.layout_panes(80, 14);
        dwell(&mut workspace, now + 2 * DWELL);
        let file = workspace.coverage_file(workspace.active_pane()).unwrap();
        assert!(file.seen(6));
        assert!(!file.seen(0));
    }
}

#[tokio::test]
async fn project_refresh_excludes_directories_and_rejects_a_stale_reply() {
    let (_directory, path, mut workspace) = fixture("first\nsecond\nthird");
    let root = path.parent().unwrap();
    let excluded = root.join("generated");
    fs::create_dir(&excluded).unwrap();
    fs::write(excluded.join("out.txt"), "out").unwrap();
    let now = Instant::now();
    workspace.start_coverage(root.into(), Scope::Project, Vec::new());
    let stale = workspace.next_coverage_scan(now).0.unwrap();
    workspace.exclude_coverage(excluded.clone());
    workspace.finish_coverage_scan(stale.run().await, now);
    assert!(workspace.active_coverage().unwrap().files.is_empty());
    scan(&mut workspace, now).await;
    assert_eq!(counts(workspace.active_coverage().unwrap()), (0, 3, 0, 1));
    workspace.coverage_command(CoverageCommand::Status);
    assert_eq!(
        workspace.take_feedback(),
        "Exploration: Seen 0/3 lines · 0/1 files visited"
    );
    workspace.coverage_command(CoverageCommand::Mark(true));
    assert_eq!(workspace.take_feedback(), COMPLETE_FEEDBACK);
    assert!(!workspace.coverage_feedback_stale(COMPLETE_FEEDBACK));
    let new = root.join("new.txt");
    fs::write(&new, "new addition").unwrap();
    scan(&mut workspace, now + Duration::from_secs(4)).await;
    assert_eq!(counts(workspace.active_coverage().unwrap()), (3, 4, 1, 2));
    assert!(workspace.coverage_feedback_stale(COMPLETE_FEEDBACK));
    assert!(!workspace.coverage_feedback_stale("Written"));
    assert!(workspace.message.is_empty());
    assert_eq!(workspace.coverage_target(false), Some((new, 0)));
    assert_eq!(workspace.document.path(), Some(path.as_path()));
    assert_eq!(workspace.cursor_line(), 0);
}

#[test]
fn visual_marks_and_navigation_use_unseen_regions_not_each_line() {
    let (_directory, path, mut workspace) = fixture("a\nb\nc\nd\ne\nf\ng\nh\ni\n");
    workspace.coverage_command(CoverageCommand::File);
    keys(&mut workspace, "3GVjj");
    workspace.coverage_command(CoverageCommand::Mark(true));
    assert_eq!(counts(workspace.active_coverage().unwrap()), (3, 10, 1, 1));
    assert_eq!(workspace.coverage_target(false), Some((path.clone(), 5)));
    assert_eq!(workspace.coverage_target(true), Some((path.clone(), 0)));
    keys(&mut workspace, "G");
    assert_eq!(workspace.coverage_target(false), Some((path, 0)));
    workspace.coverage_command(CoverageCommand::Pause);
    assert!(workspace.coverage_target(false).is_none());
    workspace.coverage_command(CoverageCommand::Pause);
    assert_eq!(counts(workspace.active_coverage().unwrap()), (3, 10, 1, 1));
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit_all(root: &Path) {
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Den",
            "-c",
            "user.email=den@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    );
}

#[tokio::test]
async fn rejected_compare_reactivates_the_previous_review_without_reopening_it() {
    let (_directory, path, _) = fixture("base\n");
    let root = path.parent().unwrap();
    git(root, &["init", "-qb", "main"]);
    commit_all(root);
    git(root, &["switch", "-qc", "feature"]);
    fs::write(&path, "feature\n").unwrap();
    commit_all(root);
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.layout_panes(100, 25);
    let now = Instant::now();
    workspace.start_coverage(
        root.into(),
        Scope::Diff(ReviewSpec::Compare("main...HEAD".into())),
        Vec::new(),
    );
    scan(&mut workspace, now).await;
    let Some(Effect::GitDiff(open)) = workspace.next_coverage_open() else {
        panic!("expected a comparison open");
    };
    workspace.finish_coverage_diff_jump(open.run().await);
    keys(&mut workspace, "j");
    workspace.coverage_command(CoverageCommand::Mark(true));
    let original = workspace.active_coverage().unwrap().id;
    let at = workspace.coverage_location();
    assert_eq!(counts(workspace.active_coverage().unwrap()), (2, 2, 1, 1));

    keys(&mut workspace, " xxsingle");
    workspace.handle(Input::Enter);
    keys(&mut workspace, "no-such-ref");
    workspace.handle(Input::Enter);
    let rejected = workspace.active_coverage().unwrap().id;
    assert_ne!(original, rejected);
    let progress = workspace.exploration_progress().unwrap();
    assert!(matches!(progress.unit, ProgressUnit::ChangedRows));
    assert_eq!(progress.percent(), 0);
    assert_eq!(
        workspace.coverage_status().as_deref(),
        Some("Seen 0/0 changed rows · 0/0 files visited")
    );
    scan(&mut workspace, now).await;
    assert_eq!(workspace.active_coverage().unwrap().id, original);
    assert_eq!(counts(workspace.active_coverage().unwrap()), (2, 2, 1, 1));
    assert!(workspace.coverage_location() == at);
    assert!(workspace.next_coverage_open().is_none());
    assert!(workspace.message.starts_with("Cannot start exploration:"));
    assert!(workspace.message.contains("no-such-ref"));
    assert!(workspace.next_coverage_scan(now).0.is_none());
    scan(&mut workspace, now + Duration::from_secs(4)).await;
    assert_eq!(workspace.explorations.sets.len(), 1);

    let mut state = CoverageState::default();
    workspace.take_coverage_changes().apply(&mut state);
    let mut restarted = Workspace::open(&path).unwrap();
    restarted.restore_coverage_state(state);
    assert!(restarted.active_coverage().is_none());
    assert_eq!(
        restarted
            .coverage_sets()
            .map(|set| set.id)
            .collect::<Vec<_>>(),
        [original]
    );
}

#[tokio::test]
async fn rejected_first_scan_cannot_replace_a_newer_activation_or_persist() {
    let (_directory, path, mut workspace) = fixture("base\n");
    let root = path.parent().unwrap();
    git(root, &["init", "-q"]);
    commit_all(root);
    let invalid = Scope::Diff(ReviewSpec::Compare("no-such-ref..HEAD".into()));
    let now = Instant::now();
    workspace.coverage_command(CoverageCommand::File);
    let first = workspace.active_coverage().unwrap().id;
    workspace.start_coverage(root.into(), invalid.clone(), Vec::new());
    let rejected = workspace.active_coverage().unwrap().id;
    let scan = workspace.next_coverage_scan(now).0.unwrap();
    workspace.coverage_command(CoverageCommand::File);
    let later = workspace.active_coverage().unwrap().id;
    let feedback = workspace.message.clone();
    workspace.finish_coverage_scan(scan.run().await, now);
    assert_eq!(workspace.active_coverage().unwrap().id, later);
    assert_eq!(workspace.message, feedback);
    assert_eq!(workspace.explorations.previous, Some(first));
    assert!(!workspace.explorations.sets.contains_key(&rejected));

    // Quitting before another unverified start returns must not save it either.
    workspace.start_coverage(root.into(), invalid, Vec::new());
    let mut state = CoverageState::default();
    workspace.take_coverage_changes().apply(&mut state);
    let mut restarted = Workspace::open(&path).unwrap();
    restarted.restore_coverage_state(state);
    let ids: BTreeSet<_> = restarted.coverage_sets().map(|set| set.id).collect();
    assert_eq!(ids, BTreeSet::from([first, later]));
}

#[test]
fn a_visual_mark_exits_selection_but_only_a_later_move_starts_dwell() {
    let (_directory, _, mut workspace) = fixture(&"line text\n".repeat(80));
    workspace.layout_panes(80, 14);
    workspace.coverage_command(CoverageCommand::File);
    workspace.coverage_command(CoverageCommand::Mark(true));
    let now = Instant::now();
    keys(&mut workspace, "22GVjj$ xu");
    assert_eq!(workspace.modal.mode(), Mode::Normal);
    assert!(workspace.view.selection.is_none());
    assert_eq!(workspace.active_coverage().unwrap().progress().seen, 78);
    workspace.layout_panes(80, 14);
    assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
    assert_eq!(workspace.tick_coverage(now + DWELL), CoverageTick::Idle);
    keys(&mut workspace, "22gg");
    workspace.layout_panes(80, 14);
    dwell(&mut workspace, now + 2 * DWELL);
    assert_eq!(workspace.active_coverage().unwrap().progress().seen, 81);
}

#[tokio::test]
async fn staging_and_unstaging_save_a_paused_destination_when_no_peer_exists() {
    for (from, to) in [
        (ReviewSpec::Unstaged, ReviewSpec::Staged),
        (ReviewSpec::Staged, ReviewSpec::Unstaged),
    ] {
        let (_directory, path, _) = fixture("base\n");
        let root = path.parent().unwrap();
        let excluded = root.join("generated");
        fs::create_dir(&excluded).unwrap();
        fs::write(excluded.join("out.txt"), "not reviewed before\n").unwrap();
        git(root, &["init", "-q"]);
        commit_all(root);
        fs::write(&path, "after\n").unwrap();
        fs::write(excluded.join("out.txt"), "not reviewed after\n").unwrap();
        if from == ReviewSpec::Staged {
            git(root, &["add", "."]);
        }
        let now = Instant::now();
        let mut workspace = Workspace::new(Document::from_text(""));
        workspace.start_coverage(root.into(), Scope::Diff(from.clone()), Vec::new());
        workspace.exclude_coverage(excluded.clone());
        scan(&mut workspace, now).await;
        let origin = workspace.active_coverage().unwrap().id;
        let file = workspace
            .explorations
            .active_mut()
            .unwrap()
            .files
            .get_mut(&path)
            .unwrap();
        assert_eq!(file.counts(), (0, 2));
        assert!(file.set_seen(0..2, true));
        assert_eq!(workspace.coverage_sets().count(), 1);
        if from == ReviewSpec::Staged {
            git(root, &["reset", "-q", "HEAD", "--", "."]);
        } else {
            git(root, &["add", "."]);
        }
        scan(&mut workspace, now + Duration::from_secs(4)).await;
        assert_eq!(workspace.active_coverage().unwrap().id, origin);
        assert_eq!(counts(workspace.active_coverage().unwrap()), (0, 0, 0, 0));
        let scope = Scope::Diff(to);
        let destination = workspace
            .coverage_sets()
            .find(|set| set.scope == scope)
            .unwrap();
        let saved = destination.id;
        assert_eq!(destination.files[&path].counts(), (2, 2));
        assert_eq!(
            destination.files[&excluded.join("out.txt")].counts(),
            (0, 2)
        );
        assert_eq!(counts(destination), (2, 4, 1, 2));
        assert!(!destination.requested);
        scan(&mut workspace, now + Duration::from_secs(8)).await;
        assert_eq!(workspace.coverage_sets().count(), 2);

        let mut state = CoverageState::default();
        workspace.take_coverage_changes().apply(&mut state);
        assert!(state.valid());
        let mut restarted = Workspace::new(Document::from_text(""));
        restarted.restore_coverage_state(state);
        assert!(restarted.active_coverage().is_none());
        restarted.resume_coverage(saved);
        scan(&mut restarted, now).await;
        assert_eq!(counts(restarted.active_coverage().unwrap()), (2, 4, 1, 2));
        restarted.start_coverage(root.into(), scope, Vec::new());
        scan(&mut restarted, now).await;
        assert_eq!(counts(restarted.active_coverage().unwrap()), (0, 4, 0, 2));
        assert_eq!(counts(&restarted.explorations.sets[&saved]), (2, 4, 1, 2));
    }
}

#[tokio::test]
async fn a_transfer_does_not_add_a_duplicate_or_exceed_the_set_limit() {
    for at_limit in [false, true] {
        let (_directory, path, _) = fixture("base\n");
        let mut workspace = Workspace::new(Document::from_text(""));
        let root = path.parent().unwrap();
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        git(root, &["init", "-q"]);
        commit_all(root);
        fs::write(&path, "after\n").unwrap();
        if at_limit {
            for _ in 1..MAX_SETS {
                workspace.start_coverage(root.into(), Scope::Files, vec![path.clone()]);
            }
        }
        let now = Instant::now();
        workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Unstaged), Vec::new());
        scan(&mut workspace, now).await;
        let origin = workspace.active_coverage().unwrap().id;
        assert!(
            workspace
                .explorations
                .active_mut()
                .unwrap()
                .files
                .get_mut(&path)
                .unwrap()
                .set_seen(0..2, true)
        );
        git(root, &["add", "."]);
        let later = now + Duration::from_secs(4);
        let refresh = workspace.next_coverage_scan(later).0.unwrap();
        let destination = Scope::Diff(ReviewSpec::Staged);
        if !at_limit {
            // A user-requested New wasn't in this refresh ticket, and its
            // start directory hasn't been resolved to the checkout root yet.
            workspace.start_coverage(nested, destination.clone(), Vec::new());
        }
        workspace.finish_coverage_scan(refresh.run().await, later);
        assert_eq!(counts(&workspace.explorations.sets[&origin]), (0, 0, 0, 0));
        if at_limit {
            assert_eq!(workspace.coverage_sets().count(), MAX_SETS);
            assert!(
                !workspace
                    .coverage_sets()
                    .any(|set| set.scope == destination)
            );
        } else {
            scan(&mut workspace, later).await;
            assert_eq!(workspace.coverage_sets().count(), 2);
            assert_eq!(workspace.active_coverage().unwrap().scope, destination);
            assert_eq!(counts(workspace.active_coverage().unwrap()), (0, 2, 0, 1));
        }
    }
}

#[tokio::test]
async fn staging_and_unstaging_move_identified_visits_between_existing_sets() {
    let (_directory, path, _) = fixture("base\n");
    let root = path.parent().unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "source.txt"]);
    git(
        root,
        &[
            "-c",
            "user.name=Den",
            "-c",
            "user.email=den@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    );
    fs::write(&path, "after\n").unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    let now = Instant::now();
    workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Staged), Vec::new());
    scan(&mut workspace, now).await;
    let staged = workspace.active_coverage().unwrap().id;
    workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    scan(&mut workspace, now).await;
    let unstaged = workspace.active_coverage().unwrap().id;
    let file = workspace
        .explorations
        .active_mut()
        .unwrap()
        .files
        .get_mut(&path)
        .unwrap();
    assert_eq!(file.counts(), (0, 2));
    file.set_seen(1..2, true);

    git(root, &["add", "source.txt"]);
    scan(&mut workspace, now + Duration::from_secs(4)).await;
    assert_eq!(workspace.active_coverage().unwrap().id, unstaged);
    assert_eq!(counts(workspace.active_coverage().unwrap()), (0, 0, 0, 0));
    let file = &workspace.explorations.sets[&staged].files[&path];
    assert!(!file.seen(0));
    assert!(file.seen(1));

    git(root, &["reset", "-q", "HEAD", "--", "source.txt"]);
    scan(&mut workspace, now + Duration::from_secs(8)).await;
    let file = &workspace.active_coverage().unwrap().files[&path];
    assert_eq!(file.counts(), (1, 2));
    assert!(file.seen(1));
    workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    scan(&mut workspace, now + Duration::from_secs(8)).await;
    assert_eq!(counts(workspace.active_coverage().unwrap()), (0, 2, 0, 1));
}

#[tokio::test]
async fn visiting_an_unstaged_file_with_a_deletion_keeps_its_live_buffer_editable() {
    let (_directory, path, _) = fixture("before\nremoved\nafter\n");
    let root = path.parent().unwrap();
    git(root, &["init", "-qb", "main"]);
    commit_all(root);
    fs::write(&path, "before\nafter\n").unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    workspace.layout_panes(100, 25);
    workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    scan(&mut workspace, Instant::now()).await;
    let Some(Effect::GitDiff(open)) = workspace.next_coverage_open() else {
        panic!("expected a comparison open");
    };
    workspace.finish_coverage_diff_jump(open.run().await);
    let live = workspace.active_document_id();

    for (cursor_line, visited) in [(1, 0), (0, 1)] {
        assert_eq!(
            workspace.active_coverage().unwrap().files[&path].counts(),
            (visited, 1)
        );
        keys(&mut workspace, " xf");
        let Some(Effect::GitDiff(visit)) = workspace.handle(Input::Enter) else {
            panic!("expected a comparison file visit");
        };
        workspace.finish_coverage_diff_jump(visit.run().await);
        assert!(
            workspace.diff_text().is_none(),
            "file visit opened a reader"
        );
        assert_eq!(workspace.active_document_id(), live);
        assert_eq!(workspace.document.path(), Some(path.as_path()));
        assert_eq!(workspace.cursor_line(), cursor_line);
        workspace.coverage_command(CoverageCommand::Mark(true));
    }

    keys(&mut workspace, "i!");
    workspace.handle(Input::Escape);
    assert_eq!(
        workspace.document.snapshot().to_string(),
        "!before\nafter\n"
    );
    keys(&mut workspace, "u");
    assert_eq!(workspace.document.snapshot().to_string(), "before\nafter\n");
}

#[tokio::test]
async fn visiting_a_missing_unstaged_file_still_lands_on_its_removed_row() {
    let (_directory, path, _) = fixture("removed file\n");
    let root = path.parent().unwrap();
    git(root, &["init", "-qb", "main"]);
    commit_all(root);
    fs::remove_file(&path).unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    workspace.layout_panes(100, 25);
    workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    scan(&mut workspace, Instant::now()).await;
    let Some(Effect::GitDiff(open)) = workspace.next_coverage_open() else {
        panic!("expected a comparison open");
    };
    workspace.finish_coverage_diff_jump(open.run().await);

    keys(&mut workspace, " xf");
    let Some(Effect::GitDiff(visit)) = workspace.handle(Input::Enter) else {
        panic!("expected a comparison file visit");
    };
    workspace.finish_coverage_diff_jump(visit.run().await);
    let snapshot = workspace.diff_text().expect("missing file snapshot");
    assert_eq!(
        snapshot.document.line(snapshot.cursor_line()),
        "removed file"
    );
    assert!(workspace.document.path().is_none());
    assert!(!path.exists());
}

#[tokio::test]
async fn unseen_diff_jumps_dwell_and_shade_only_the_final_hunk() {
    let original = (0..32)
        .map(|row| format!("line {row}\n"))
        .collect::<String>();
    let (_directory, path, _) = fixture(&original);
    let root = path.parent().unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "source.txt"]);
    git(
        root,
        &[
            "-c",
            "user.name=Den",
            "-c",
            "user.email=den@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    );
    fs::write(
        &path,
        original
            .replace("line 3\n", "first change\n")
            .replace("line 24\n", "second change\n"),
    )
    .unwrap();
    git(root, &["add", "source.txt"]);
    let mut workspace = Workspace::new(Document::from_text(""));
    workspace.layout_panes(100, 25);
    let now = Instant::now();
    workspace.start_coverage(root.into(), Scope::Diff(ReviewSpec::Staged), Vec::new());
    scan(&mut workspace, now).await;
    let Some(Effect::GitDiff(open)) = workspace.next_coverage_open() else {
        panic!("expected a diff open")
    };
    workspace.finish_coverage_diff_jump(open.run().await);
    workspace.layout_panes(100, 25);
    assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
    assert_eq!(counts(workspace.active_coverage().unwrap()), (0, 4, 0, 1));
    let mut visited_hunks = Vec::new();
    for _ in 0..2 {
        workspace.handle(Input::Char(']'));
        let Some(Effect::GitDiff(jump)) = workspace.handle(Input::Char('u')) else {
            panic!("expected an unseen hunk")
        };
        workspace.finish_coverage_diff_jump(jump.run().await);
        workspace.layout_panes(100, 25);
        visited_hunks.push(
            workspace
                .diff_viewer(workspace.active_pane())
                .unwrap()
                .snapshot_position()
                .0,
        );
    }
    assert_eq!(visited_hunks, [0, 1]);
    dwell(&mut workspace, now);
    let file = &workspace.active_coverage().unwrap().files[&path];
    assert!(!file.seen(0) && !file.seen(1));
    let visited = [file.seen(2), file.seen(3)];
    assert!(visited.contains(&true));

    // The reader's local row zero is not the first ordinal of this review.
    keys(&mut workspace, "g/g/");
    assert!(workspace.comparison_hunk_focused());
    workspace.coverage_command(CoverageCommand::ToggleShading);
    workspace.take_feedback();
    let mut terminal = Terminal::new(TestBackend::new(100, 25)).unwrap();
    terminal
        .draw(|frame| crate::terminal_ui::render(frame, &mut workspace))
        .unwrap();
    let tree = workspace
        .diff_viewer(workspace.active_pane())
        .unwrap()
        .layout(100)
        .0;
    let x = usize::from(tree) + usize::from(tree != 0);
    let palette = crate::theme::Theme::MACCHIATO.exploration;
    for (sign, visited) in ["-", "+"].into_iter().zip(visited) {
        let row = terminal
            .backend()
            .buffer()
            .content()
            .as_chunks::<100>()
            .0
            .iter()
            .map(|row| &row[x..])
            .find(|row| row[5].symbol() == sign)
            .unwrap_or_else(|| panic!("missing {sign} row in the reader"));
        assert_eq!(row[2].symbol(), "2");
        assert_eq!(row[3].symbol(), "5");
        let background = if visited {
            palette.explored_background
        } else {
            palette.unexplored_background
        };
        assert!(row[..4].iter().all(|cell| cell.bg == background.into()));
        assert_ne!(row[5].bg, background.into());
    }
}

#[tokio::test]
async fn a_commit_reference_is_pinned_before_persistence_or_viewer_launch() {
    let (_directory, path, _) = fixture("one\n");
    let root = path.parent().unwrap();
    git(root, &["init", "-q"]);
    git(root, &["add", "source.txt"]);
    git(
        root,
        &[
            "-c",
            "user.name=Den",
            "-c",
            "user.email=den@example.invalid",
            "commit",
            "-qm",
            "one",
        ],
    );
    let mut workspace = Workspace::new(Document::from_text(""));
    let now = Instant::now();
    workspace.start_coverage(
        root.into(),
        Scope::Diff(ReviewSpec::Commit("HEAD".into())),
        Vec::new(),
    );
    assert!(workspace.next_coverage_open().is_none());
    scan(&mut workspace, now).await;
    let Scope::Diff(ReviewSpec::Commit(oid)) = &workspace.active_coverage().unwrap().scope else {
        panic!("expected a commit review");
    };
    assert!(matches!(oid.len(), 40 | 64));
    assert!(matches!(
        workspace.next_coverage_open(),
        Some(Effect::GitDiff(_))
    ));
    assert_eq!(
        workspace.next_coverage_scan(now + Duration::from_secs(5)).1,
        None
    );
}
