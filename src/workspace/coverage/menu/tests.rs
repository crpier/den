use std::{fs, path::Path, process::Command};

use super::*;
use crate::editing::Mode;

fn keys(workspace: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for key in text.chars() {
        if let Some(next) = workspace.handle(match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            _ => Input::Char(key),
        }) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn select(workspace: &mut Workspace, filter: &str) -> Option<Effect> {
    assert!(workspace.coverage_menu_open());
    assert!(keys(workspace, filter).is_none());
    assert_eq!(workspace.picker().unwrap().len(), 1);
    workspace.handle(Input::Enter)
}

#[test]
fn exploration_menu_keeps_keys_off_the_source_and_manages_saved_sets() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("scope.txt");
    fs::write(&path, "zero\none\ntwo").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();

    keys(&mut workspace, " xx");
    assert_eq!(workspace.picker().unwrap().title(), "Explorations");
    select(&mut workspace, "current file");
    let first = workspace.active_coverage().unwrap().id;
    keys(&mut workspace, " xv");
    assert_eq!(workspace.active_coverage().unwrap().progress().seen, 3);

    keys(&mut workspace, " xxqq-no-such-exploration");
    assert!(!workspace.should_quit);
    assert_eq!(workspace.picker().unwrap().status(), Some("No matches"));
    workspace.handle(Input::Control('c'));
    assert!(!workspace.coverage_menu_open());
    assert_eq!(workspace.document.snapshot().to_string(), "zero\none\ntwo");
    assert_eq!(workspace.cursor_line(), 0);

    keys(&mut workspace, " xp");
    assert!(workspace.active_coverage().is_none());
    keys(&mut workspace, " xp");
    assert_eq!(workspace.active_coverage().unwrap().id, first);
    keys(&mut workspace, " xx");
    select(&mut workspace, "current file");
    let second = workspace.active_coverage().unwrap().id;
    assert_ne!(second, first);
    assert_eq!(workspace.active_coverage().unwrap().progress().seen, 0);

    keys(&mut workspace, " xx");
    workspace.handle(Input::Down); // The earlier, paused set.
    workspace.handle(Input::Control('r'));
    assert_eq!(
        workspace.exploration_dialog().unwrap().title(),
        "Reset exploration"
    );
    workspace.handle(Input::Escape);
    assert_eq!(
        workspace
            .coverage_sets()
            .find(|set| set.id == first)
            .unwrap()
            .progress()
            .seen,
        3
    );
    workspace.handle(Input::Down);
    workspace.handle(Input::Control('r'));
    workspace.handle(Input::Enter);
    assert_eq!(
        workspace
            .coverage_sets()
            .find(|set| set.id == first)
            .unwrap()
            .progress()
            .seen,
        0
    );
    assert_eq!(workspace.active_coverage().unwrap().id, second);
    workspace.handle(Input::Down);
    workspace.handle(Input::Enter);
    assert_eq!(workspace.active_coverage().unwrap().id, first);

    keys(&mut workspace, " xx");
    workspace.handle(Input::Control('d'));
    assert_eq!(
        workspace.exploration_dialog().unwrap().title(),
        "Delete exploration"
    );
    workspace.handle(Input::Enter);
    assert_eq!(
        workspace
            .coverage_sets()
            .map(|set| set.id)
            .collect::<Vec<_>>(),
        [second]
    );
}

#[test]
fn visual_marks_and_unseen_jumps_preserve_source_text() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("source.txt");
    let text = "one\ntwo\nthree\nfour\nfive\nsix";
    fs::write(&path, text).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    keys(&mut workspace, ":coverage\n2GVj xv");
    assert_eq!(workspace.modal.mode(), Mode::Normal);
    let file = workspace.coverage_file(workspace.active_pane()).unwrap();
    assert_eq!(file.counts(), (2, 6));
    assert!(file.seen(1) && file.seen(2));
    keys(&mut workspace, "gv xu");
    assert_eq!(workspace.modal.mode(), Mode::Normal);
    assert_eq!(
        workspace
            .coverage_file(workspace.active_pane())
            .unwrap()
            .counts(),
        (0, 6)
    );
    keys(&mut workspace, "gv xv]u");
    assert_eq!(workspace.cursor_line(), 3);
    keys(&mut workspace, "[u");
    assert_eq!(workspace.cursor_line(), 0);
    assert_eq!(workspace.document.snapshot().to_string(), text);
    assert_eq!(
        workspace
            .coverage_file(workspace.active_pane())
            .unwrap()
            .counts(),
        (2, 6)
    );
}

#[test]
fn file_picker_sorts_by_coverage_lands_async_and_excludes_directories() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("generated");
    fs::create_dir(&dir).unwrap();
    let a = root.path().join("a.txt");
    let b = dir.join("b.txt");
    fs::write(&a, "one\ntwo\nthree").unwrap();
    fs::write(&b, "four\nfive").unwrap();
    let mut workspace = Workspace::open(&a).unwrap();
    let Some(Effect::Open(request)) = keys(&mut workspace, &format!(":e {}\n", b.display())) else {
        panic!("expected a file open");
    };
    workspace.finish_open(request.read(None));
    keys(&mut workspace, "]b");
    assert_eq!(workspace.document.path(), Some(a.as_path()));
    workspace.start_coverage(
        root.path().to_owned(),
        Scope::Files,
        vec![a.clone(), b.clone()],
    );
    keys(&mut workspace, " xv xf");
    let picker = workspace.picker().unwrap();
    assert!(picker.label(0).unwrap().contains("0/2 · generated/b.txt"));
    assert!(picker.label(1).unwrap().contains("3/3 · a.txt"));
    let Some(Effect::Open(canceled)) = workspace.handle(Input::Enter) else {
        panic!("expected an async open of the least-explored file");
    };
    assert!(workspace.picker_opening());
    keys(&mut workspace, "dd");
    assert_eq!(workspace.document.snapshot().to_string(), "one\ntwo\nthree");
    workspace.handle(Input::Escape);
    workspace.finish_open(canceled.read(None));
    assert_eq!(workspace.document.path(), Some(a.as_path()));
    assert_eq!(workspace.picker().unwrap().selection(), 0);
    let Some(Effect::Open(request)) = workspace.handle(Input::Enter) else {
        panic!("expected a second open of the least-explored file");
    };
    assert_eq!(workspace.document.path(), Some(a.as_path()));
    workspace.finish_open(request.read(None));
    assert_eq!(workspace.document.path(), Some(b.as_path()));
    assert_eq!(workspace.cursor_line(), 0);
    keys(&mut workspace, " xe");
    select(&mut workspace, "directory");
    assert!(workspace.active_coverage().unwrap().excluded.contains(&dir));
    keys(&mut workspace, " xf");
    assert_eq!(workspace.picker().unwrap().len(), 1);
}

#[test]
fn project_choice_uses_the_pinned_root() {
    let source = tempfile::tempdir().unwrap();
    let path = source.path().join("scope.txt");
    fs::write(&path, "outside the pinned project").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let project = tempfile::tempdir().unwrap();
    workspace.project_root = Some(project.path().to_owned());

    keys(&mut workspace, ":coverage menu\n");
    select(&mut workspace, "new · project");
    let scope = workspace.active_coverage().unwrap();
    assert_eq!(scope.scope, Scope::Project);
    assert_eq!(scope.root, project.path());
}

#[test]
fn revision_entry_distinguishes_fixed_commit_and_live_comparison() {
    let root = tempfile::tempdir().unwrap();
    let mut workspace = Workspace::new(crate::document::Document::from_text(""));
    workspace.project_root = Some(root.path().to_owned());
    keys(&mut workspace, " xx");
    select(&mut workspace, "single commit");
    keys(&mut workspace, "HEAD..main\n");
    assert_eq!(
        workspace.exploration_dialog().unwrap().detail(),
        Some("Use one commit hash or ref (e.g. HEAD)")
    );
    workspace.handle(Input::Control('u'));
    let input = workspace.focused_input();
    assert_eq!((input.prompt_prefix, input.mode), (Some('>'), Mode::Insert));
    keys(&mut workspace, "HEAD\x1b10001i\n");
    assert!(workspace.active_coverage().is_none());
    assert!(workspace.focused_input().insert_rejection.is_some());
    workspace.handle(Input::Escape);
    assert!(workspace.focused_input().insert_rejection.is_none());
    assert!(workspace.exploration_dialog().is_some());
    workspace.handle(Input::Enter);
    assert_eq!(
        workspace.active_coverage().unwrap().scope,
        Scope::Diff(ReviewSpec::Commit("HEAD".into()))
    );
    keys(&mut workspace, " xx");
    select(&mut workspace, "compare git revisions");
    keys(&mut workspace, "main...HEAD\n");
    assert_eq!(
        workspace.active_coverage().unwrap().scope,
        Scope::Diff(ReviewSpec::Compare("main...HEAD".into()))
    );
    assert_eq!(
        Revision::Compare.parse("abc..def"),
        Some(ReviewSpec::Compare("abc..def".into()))
    );
    assert!(Revision::Compare.parse("--cached..HEAD").is_none());
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn unstaged_exploration_reuses_its_parked_pane_even_when_the_buffer_is_shared() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().canonicalize().unwrap();
    let path = root.join("source.txt");
    git(&root, &["init", "-q"]);
    fs::write(&path, "one\ntwo\nfour\nfive\nsix\n").unwrap();
    git(&root, &["add", "source.txt"]);
    fs::write(&path, "one\ntwo\nthree\nfour\nfive\nsix\n").unwrap();

    let mut workspace = Workspace::open(&path).unwrap();
    let source = workspace.active_pane();
    let document = workspace.active_document_id();
    keys(&mut workspace, " xx");
    select(&mut workspace, "new · unstaged changes");
    let now = std::time::Instant::now();
    let scan = workspace.next_coverage_scan(now).0.unwrap();
    workspace.finish_coverage_scan(scan.run().await, now);
    let Some(Effect::GitDiff(open)) = workspace.next_coverage_open() else {
        panic!("expected a new unstaged review: {}", workspace.message);
    };
    workspace.finish_git_diff(open.run().await);
    let review = workspace.active_pane();
    let exploration = workspace.active_coverage().unwrap().id;
    assert_ne!(review, source);
    assert_eq!(workspace.active_document_id(), document);

    keys(&mut workspace, "5G:split\n6G");
    let sibling = workspace.active_pane();
    assert_ne!(sibling, review);
    assert_eq!(workspace.active_document_id(), document);
    assert!(workspace.diff_viewer(sibling).is_none());
    keys(&mut workspace, "gt2G xp");
    assert_eq!(workspace.active_pane(), source);
    assert_eq!(workspace.cursor_line(), 1);
    assert!(workspace.active_coverage().is_none());

    keys(&mut workspace, " xx");
    select(&mut workspace, "paused");
    let resume = workspace.next_coverage_open();
    assert_eq!(workspace.active_pane(), review);
    assert!(resume.is_none(), "the existing review is already ready");
    assert_eq!(workspace.active_coverage().unwrap().id, exploration);
    assert_eq!(workspace.cursor_line(), 4);
    assert_eq!(workspace.pane_count(), 2);

    keys(&mut workspace, "gt");
    assert_eq!(workspace.active_pane(), source);
    assert_eq!(workspace.cursor_line(), 1);
    let Some(Effect::GitDiff(jump)) = keys(&mut workspace, "]u") else {
        panic!(
            "expected a jump to the unexplored addition: {}",
            workspace.message
        );
    };
    workspace.finish_git_diff(jump.run().await);
    assert_eq!(workspace.active_pane(), review);
    assert_eq!(workspace.diff_coverage_position(), Some((path, 0)));
    assert_eq!(workspace.tab_count(), 2);
    workspace.handle(Input::Control('w'));
    keys(&mut workspace, "p");
    assert_eq!(workspace.active_pane(), sibling);
    assert_eq!(workspace.cursor_line(), 5);
}

#[tokio::test]
async fn staged_diff_shares_the_exploration_dispatch_without_stealing_existing_chords() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    let a = root.path().join("a.txt");
    let b = root.path().join("b.txt");
    for path in [&a, &b] {
        fs::write(path, "original\na\nb\nc\nd\ne\nf\ng\nh\ni\nj\nlast\n").unwrap();
    }
    git(root.path(), &["add", "."]);
    git(
        root.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ],
    );
    for path in [&a, &b] {
        fs::write(path, "updated\na\nb\nc\nd\ne\nf\ng\nh\ni\nj\nchanged\n").unwrap();
    }
    git(root.path(), &["add", "."]);
    let mut workspace = Workspace::open(&a).unwrap();
    let Some(Effect::GitDiff(request)) = keys(&mut workspace, ":gitdiffall --staged --no-tree\n")
    else {
        panic!("expected a staged diff request");
    };
    workspace.finish_git_diff(request.run().await);
    assert!(workspace.diff_tool_focus());
    let pane = workspace.active_pane();
    let snapshot = workspace.document.snapshot();

    for mapping in [" xf", " xp", " xe", " xr", " xv", " xu", "]u", "[u"] {
        keys(&mut workspace, mapping);
        assert!(
            workspace.message.to_lowercase().contains("exploration"),
            "{mapping:?}: {}",
            workspace.message
        );
        assert!(!workspace.coverage_menu_open());
    }
    keys(&mut workspace, " xx");
    assert_eq!(workspace.picker().unwrap().title(), "Explorations");
    keys(&mut workspace, "q");
    assert!(workspace.diff_tool_focus() && !workspace.should_quit);
    workspace.handle(Input::Control('c'));

    keys(&mut workspace, " xq"); // Unknown suffix must not quit.
    assert!(workspace.diff_tool_focus() && !workspace.should_quit);
    keys(&mut workspace, "]c");
    assert_eq!(
        workspace.diff_viewer(pane).unwrap().snapshot_position().0,
        1
    );
    keys(&mut workspace, "[c");
    assert_eq!(
        workspace.diff_viewer(pane).unwrap().snapshot_position().0,
        0
    );
    let Some(Effect::GitDiff(request)) = keys(&mut workspace, "]f") else {
        panic!("expected a changed-file jump");
    };
    assert_eq!(
        workspace.document.snapshot().to_string(),
        snapshot.to_string()
    );
    workspace.finish_git_diff(request.run().await);
    assert_eq!(
        workspace
            .diff_viewer(pane)
            .unwrap()
            .data
            .selected
            .as_ref()
            .unwrap()
            .path,
        b
    );
    keys(&mut workspace, " xx");
    select(&mut workspace, "open git comparison");
    assert_eq!(
        workspace.active_coverage().unwrap().scope,
        Scope::Diff(ReviewSpec::Staged)
    );

    let now = std::time::Instant::now();
    let (scan, _) = workspace.next_coverage_scan(now);
    workspace.finish_coverage_scan(scan.unwrap().run().await, now);
    let progress = workspace.exploration_progress().unwrap();
    assert_eq!((progress.total, progress.total_files), (8, 2));
    keys(&mut workspace, " xv");
    assert_eq!(workspace.exploration_progress().unwrap().seen, 4);
    keys(&mut workspace, " xu");
    assert_eq!(workspace.exploration_progress().unwrap().seen, 0);
    keys(&mut workspace, "j"); // Move off the comparison header onto its first changed row.
    assert_eq!(workspace.diff_coverage_position(), Some((b.clone(), 0)));
    assert_eq!(workspace.coverage_target(true), Some((a.clone(), 2)));
    let Some(Effect::GitDiff(jump)) = keys(&mut workspace, "[u") else {
        panic!(
            "expected a jump to unexplored diff rows: {}",
            workspace.message
        );
    };
    workspace.finish_git_diff(jump.run().await);
    assert_eq!(
        workspace.diff_coverage_position(),
        Some((a.clone(), 2)),
        "{}",
        workspace.message
    );
    assert_eq!(
        workspace.diff_viewer(pane).unwrap().snapshot_position().0,
        1
    );
    assert_eq!(workspace.coverage_target(false), Some((b.clone(), 0)));
    let Some(Effect::GitDiff(jump)) = keys(&mut workspace, "]u") else {
        panic!(
            "expected a forward jump across files: {}",
            workspace.message
        );
    };
    workspace.finish_git_diff(jump.run().await);
    assert_eq!(workspace.diff_coverage_position(), Some((b.clone(), 0)));
    assert_eq!(
        workspace.diff_viewer(pane).unwrap().snapshot_position().0,
        0
    );
    keys(&mut workspace, " xf");
    assert_eq!(workspace.picker().unwrap().len(), 2);
    let Some(Effect::GitDiff(jump)) = select(&mut workspace, "a.txt") else {
        panic!("expected a diff target from the file picker");
    };
    workspace.finish_git_diff(jump.run().await);
    assert_eq!(workspace.diff_coverage_position().unwrap().0, a);
    keys(&mut workspace, " xe");
    select(&mut workspace, "b.txt");
    assert_eq!(workspace.exploration_progress().unwrap().total_files, 1);
    keys(&mut workspace, " xr");
    assert!(workspace.next_coverage_scan(now).0.is_some());
    keys(&mut workspace, " xp");
    assert!(workspace.active_coverage().is_none());
    keys(&mut workspace, " xp");
    assert!(workspace.active_coverage().is_some());
    assert!(workspace.diff_tool_focus());
    assert_eq!(
        workspace
            .diff_viewer(workspace.active_pane())
            .unwrap()
            .review_spec(),
        ReviewSpec::Staged
    );
    keys(&mut workspace, "q");
    assert!(!workspace.diff_tool_focus());
    assert!(!workspace.should_quit);
}
