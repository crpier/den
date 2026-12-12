use super::{DiffHunk, ReviewSpec, review_files};
use crate::{
    editing::Input,
    workspace::{
        Effect, Workspace,
        coverage::{CoverageTick, Scope, diff::Visit},
    },
};
use crop::Rope;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Instant,
};

fn git(root: &Path, args: &[&str]) -> String {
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
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

fn repo() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.name", "Review Tests"]);
    git(
        root,
        &["config", "user.email", "review-tests@example.invalid"],
    );
    git(root, &["config", "commit.gpgsign", "false"]);
    repo
}

fn commit(root: &Path, message: &str) -> String {
    git(root, &["add", "--all"]);
    git(root, &["commit", "-m", message]);
    git(root, &["rev-parse", "HEAD"])
}

fn added(hunks: &[Arc<DiffHunk>]) -> Vec<&str> {
    hunks
        .iter()
        .flat_map(|hunk| hunk.new.iter().map(|line| line.text.as_str()))
        .collect()
}

fn removed(hunks: &[Arc<DiffHunk>]) -> Vec<&str> {
    hunks
        .iter()
        .flat_map(|hunk| hunk.old.iter().map(|line| line.text.as_str()))
        .collect()
}

#[tokio::test]
async fn root_commit_is_pinned_and_ignores_the_index_disk_and_live_buffer() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let directory = root.join("nested");
    fs::create_dir(&directory).unwrap();
    let text = directory.join("-file\n:with spaces.txt");
    fs::write(&text, "first line\nfinal line").unwrap();
    fs::write(directory.join("binary"), b"\x00\xFF\n").unwrap();
    let first = commit(&root, "root");
    git(&root, &["tag", "-a", "original", "-m", "original"]);
    let (resolved_root, pinned, files) = review_files(
        directory,
        ReviewSpec::Commit("original".into()),
        BTreeMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(resolved_root, root);
    assert_eq!(pinned, ReviewSpec::Commit(first));
    assert_eq!(files.keys().collect::<Vec<_>>(), [&text]);
    assert_eq!(added(&files[&text]), ["first line", "final line"]);
    assert!(files[&text][0].new[1].no_newline);
    assert!(removed(&files[&text]).is_empty());

    fs::write(&text, "second commit\n").unwrap();
    let second = commit(&root, "second");
    fs::write(&text, "index\n").unwrap();
    git(&root, &["add", "--all"]);
    fs::write(&text, "disk\n").unwrap();
    let before = fs::read(root.join(".git/index")).unwrap();
    let buffers = BTreeMap::from([(text.clone(), Rope::from("live\n"))]);
    let (_, resolved, files) = review_files(root.clone(), pinned.clone(), buffers.clone())
        .await
        .unwrap();
    assert_eq!(resolved, pinned);
    assert_eq!(added(&files[&text]), ["first line", "final line"]);
    let (_, tip, files) = review_files(
        root.clone(),
        ReviewSpec::Commit("HEAD".into()),
        buffers.clone(),
    )
    .await
    .unwrap();
    assert_eq!(tip, ReviewSpec::Commit(second));
    assert_eq!(added(&files[&text]), ["second commit"]);
    assert_eq!(removed(&files[&text]), ["first line", "final line"]);
    let (_, _, staged) = review_files(root.clone(), ReviewSpec::Staged, buffers.clone())
        .await
        .unwrap();
    let (_, _, unstaged) = review_files(root.clone(), ReviewSpec::Unstaged, buffers)
        .await
        .unwrap();
    assert_eq!(added(&staged[&text]), ["index"]);
    assert_eq!(removed(&unstaged[&text]), ["index"]);
    assert_eq!(added(&unstaged[&text]), ["live"]);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), before);
    assert_eq!(fs::read_to_string(text).unwrap(), "disk\n");
}

#[tokio::test]
async fn review_skips_unsupported_files_but_keeps_supported_text() {
    let subrepo = repo();
    fs::write(subrepo.path().join("file"), "nested\n").unwrap();
    let sub_commit = commit(subrepo.path(), "nested");
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    git(
        &root,
        &["clone", subrepo.path().to_str().unwrap(), "nested"],
    );
    git(
        &root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sub_commit},nested"),
        ],
    );
    let good = root.join("settings.toml");
    fs::write(&good, "key = 1\n").unwrap();
    fs::write(root.join("binary"), b"\x00\xff").unwrap();
    fs::write(root.join("non-utf8"), b"\xff\n").unwrap();
    fs::write(root.join("oversized"), vec![b'a'; super::SOURCE_LIMIT + 1]).unwrap();
    fs::write(root.join("empty"), b"").unwrap();
    let buffers = BTreeMap::from([(root.join("nested/file"), Rope::from("live nested\n"))]);
    let (_, _, unstaged) = review_files(root.clone(), ReviewSpec::Unstaged, buffers)
        .await
        .unwrap();
    git(&root, &["add", "--all"]);
    let (_, _, staged) = review_files(root, ReviewSpec::Staged, BTreeMap::new())
        .await
        .unwrap();
    for files in [unstaged, staged] {
        assert_eq!(files.keys().collect::<Vec<_>>(), [&good]);
        assert_eq!(added(&files[&good]), ["key = 1"]);
    }
}

#[tokio::test]
async fn object_read_failure_rejects_the_entire_review_with_its_path() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let good = root.join("good.txt");
    let missing = root.join("missing-object.txt");
    fs::write(&good, "old good\n").unwrap();
    fs::write(&missing, "old missing\n").unwrap();
    commit(&root, "base");
    fs::write(&good, "staged good\n").unwrap();
    fs::write(&missing, "staged missing\n").unwrap();
    git(&root, &["add", "--all"]);
    let oid = git(&root, &["rev-parse", ":missing-object.txt"]);
    fs::remove_file(root.join(".git/objects").join(&oid[..2]).join(&oid[2..])).unwrap();
    fs::write(&good, "unstaged good\n").unwrap();
    fs::write(&missing, "unstaged missing\n").unwrap();
    for spec in [ReviewSpec::Staged, ReviewSpec::Unstaged] {
        let error = review_files(root.clone(), spec, BTreeMap::new())
            .await
            .err()
            .expect("a missing object must not produce partial totals");
        assert!(error.contains(missing.to_str().unwrap()), "{error}");
    }

    // Also fail when the unreadable baseline is for a potential live-only change.
    fs::write(&missing, "staged missing\n").unwrap();
    let buffers = BTreeMap::from([(missing.clone(), Rope::from("live change\n"))]);
    let error = review_files(root, ReviewSpec::Unstaged, buffers)
        .await
        .err()
        .expect("a live buffer with an unreadable baseline must not disappear");
    assert!(error.contains(missing.to_str().unwrap()), "{error}");
}

#[tokio::test]
async fn endpoint_and_merge_base_comparisons_follow_git_and_only_symbols_move() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    fs::write(root.join("base"), "base\n").unwrap();
    let ancestor = commit(&root, "base");
    git(&root, &["branch", "feature"]);
    let main_file = root.join("only-main");
    fs::write(&main_file, "main\n").unwrap();
    commit(&root, "main-specific change");
    git(&root, &["switch", "feature"]);
    let feature_file = root.join("only-feature");
    fs::write(&feature_file, "feature v1\n").unwrap();
    let feature = commit(&root, "feature-specific change");
    let fixed = ReviewSpec::Compare(format!("{ancestor}..{feature}"));
    let direct = ReviewSpec::Compare("main..HEAD".into());
    let merge_base = ReviewSpec::Compare("main...HEAD".into());

    let (_, spec, files) = review_files(root.clone(), direct.clone(), BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(spec, direct);
    assert_eq!(removed(&files[&main_file]), ["main"]);
    assert_eq!(added(&files[&feature_file]), ["feature v1"]);
    let (_, spec, files) = review_files(root.clone(), merge_base.clone(), BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(spec, merge_base);
    assert_eq!(files.keys().collect::<Vec<_>>(), [&feature_file]);

    fs::write(&feature_file, "feature v2\n").unwrap();
    commit(&root, "feature moves");
    let (_, _, files) = review_files(root.clone(), spec, BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(added(&files[&feature_file]), ["feature v2"]);
    let (_, _, files) = review_files(root, fixed, BTreeMap::new()).await.unwrap();
    assert_eq!(added(&files[&feature_file]), ["feature v1"]);
}

#[tokio::test]
async fn revision_selection_rejects_options_missing_endpoints_and_non_commits() {
    let repo = repo();
    let root = repo.path();
    fs::write(root.join("file"), "text\n").unwrap();
    commit(root, "base");
    let blob = git(root, &["rev-parse", "HEAD:file"]);
    for spec in [
        ReviewSpec::Commit("--help".into()),
        ReviewSpec::Commit("HEAD\n--all".into()),
        ReviewSpec::Commit("HEAD..HEAD".into()),
        ReviewSpec::Commit("HEAD^{tree}".into()),
        ReviewSpec::Commit(blob),
        ReviewSpec::Compare("HEAD...--all".into()),
        ReviewSpec::Compare("HEAD..".into()),
        ReviewSpec::Compare("...HEAD".into()),
        ReviewSpec::Compare("HEAD....HEAD".into()),
        ReviewSpec::Compare("HEAD..HEAD..HEAD".into()),
        ReviewSpec::Compare("HEAD..no-such-ref".into()),
    ] {
        assert!(
            review_files(root.to_owned(), spec.clone(), BTreeMap::new())
                .await
                .is_err(),
            "accepted {spec:?}"
        );
    }
}

#[tokio::test]
async fn single_merge_commit_uses_its_first_parent_and_shallow_is_not_a_root() {
    let repo = repo();
    let root = repo.path();
    fs::write(root.join("base"), "base\n").unwrap();
    commit(root, "root");
    git(root, &["switch", "-c", "side"]);
    fs::write(root.join("side"), "side\n").unwrap();
    commit(root, "side");
    git(root, &["switch", "main"]);
    fs::write(root.join("first-parent"), "main\n").unwrap();
    commit(root, "main");
    git(root, &["merge", "--no-ff", "side", "-m", "merge"]);
    let (canonical, _, files) = review_files(
        root.to_owned(),
        ReviewSpec::Commit("HEAD".into()),
        BTreeMap::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        files.into_keys().collect::<Vec<_>>(),
        [canonical.join("side")]
    );

    let shallow = tempfile::tempdir().unwrap();
    git(
        shallow.path(),
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{}", root.display()),
            ".",
        ],
    );
    assert!(
        review_files(
            shallow.path().to_owned(),
            ReviewSpec::Commit("HEAD".into()),
            BTreeMap::new()
        )
        .await
        .is_err()
    );
}

async fn apply(w: &mut Workspace, effect: Option<Effect>) {
    let Some(Effect::GitDiff(request)) = effect else {
        panic!("expected a diff request: {}", w.message)
    };
    w.finish_git_diff(request.run().await);
}

fn viewer(w: &Workspace) -> &crate::workspace::panes::git_diff::DiffViewer {
    w.diff_viewer(w.active_pane()).expect("active comparison")
}

fn path(w: &Workspace) -> &Path {
    &viewer(w).data.selected.as_ref().unwrap().path
}

async fn scan_coverage(w: &mut Workspace, now: Instant) {
    let request = w.next_coverage_scan(now).0.expect("coverage scan");
    w.finish_coverage_scan(request.run().await, now);
}

async fn open_coverage_review(w: &mut Workspace) {
    let Some(Effect::GitDiff(request)) = w.next_coverage_open() else {
        panic!("expected a review activation request: {}", w.message);
    };
    w.finish_coverage_diff_jump(request.run().await);
}

#[tokio::test]
async fn review_activation_skips_binary_and_empty_files_and_resumes_without_movement() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let doc = root.join("readme.md");
    let owners = root.join("owners.toml");
    let settings = root.join("settings.toml");
    fs::write(&doc, "# Unchanged document\n").unwrap();
    commit(&root, "docs");
    let binary = root.join("fixture.bin");
    fs::write(&binary, b"binary\x00").unwrap();
    fs::write(root.join("just-empty"), "").unwrap();
    fs::write(&owners, "owner = 1\n").unwrap();
    fs::write(&settings, "setting = 1\nsecond = 2\n").unwrap();

    // Ordinary Git commands still list and select changes outside exploration.
    let mut ordinary = Workspace::open(&doc).unwrap();
    for key in ":gitdiffall".chars() {
        ordinary.handle(Input::Char(key));
    }
    let request = ordinary.handle(Input::Enter);
    apply(&mut ordinary, request).await;
    assert_eq!(path(&ordinary), binary);
    assert_eq!(
        viewer(&ordinary)
            .data
            .selected
            .as_ref()
            .unwrap()
            .hunks
            .as_ref()
            .err()
            .map(String::as_str),
        Some("Binary file cannot be compared as text")
    );

    let mut w = Workspace::open(&doc).unwrap();
    w.layout_panes(101, 19);
    let source = w.active_pane();
    w.start_coverage(root, Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    let now = Instant::now();
    scan_coverage(&mut w, now).await;
    let set = w.active_coverage().unwrap();
    let id = set.id;
    assert_eq!(set.files.keys().collect::<Vec<_>>(), [&owners, &settings]);
    open_coverage_review(&mut w).await;
    let review = w.active_pane();
    assert_eq!(path(&w), owners);
    assert_eq!(added(viewer(&w).hunks()), ["owner = 1"]);
    assert_eq!(w.tick_coverage(now), CoverageTick::Idle);
    let progress = w.exploration_progress().unwrap();
    assert_eq!((progress.seen, progress.total), (0, 3));
    assert_eq!((progress.visited_files, progress.total_files), (0, 2));

    w.handle(Input::Char(']'));
    let request = w.handle(Input::Char('f'));
    let Some(Effect::GitDiff(request)) = request else {
        panic!("expected the next changed file");
    };
    w.finish_coverage_diff_jump(request.run().await);
    assert_eq!(path(&w), settings);
    w.handle(Input::Char('j'));
    assert!(viewer(&w).editable);
    let cursor = w.view.cursor;
    assert!(cursor > 0);
    w.handle(Input::Char('g'));
    w.handle(Input::Char('T'));
    assert_eq!(w.active_pane(), source);
    w.resume_coverage(id);
    assert!(w.next_coverage_open().is_none());
    assert_eq!(w.active_pane(), review);
    assert_eq!(path(&w), settings);
    assert_eq!(w.view.cursor, cursor);
    assert_eq!(w.tick_coverage(now), CoverageTick::Idle);

    w.exclude_coverage(settings);
    w.handle(Input::Char('g'));
    w.handle(Input::Char('T'));
    w.resume_coverage(id);
    open_coverage_review(&mut w).await;
    assert_eq!(w.active_pane(), review);
    assert_eq!(path(&w), owners);
    assert_eq!(w.tab_count(), 2);
    assert_eq!(w.tick_coverage(now), CoverageTick::Idle);
}

#[tokio::test]
async fn active_eligible_file_takes_precedence_over_the_first_path() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let active = root.join("settings.toml");
    fs::write(root.join("owners.toml"), "owner = 1\n").unwrap();
    fs::write(&active, "setting = 1\n").unwrap();
    let mut w = Workspace::open(&active).unwrap();
    w.layout_panes(101, 19);
    w.start_coverage(root, Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    scan_coverage(&mut w, Instant::now()).await;
    open_coverage_review(&mut w).await;
    assert_eq!(path(&w), active);
}

#[tokio::test]
async fn viewer_jumps_and_refreshes_in_its_original_comparison() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let [a, b] = [root.join("a"), root.join("b")];
    fs::write(&a, "old a\n").unwrap();
    fs::write(&b, "old b\n").unwrap();
    commit(&root, "base");
    git(&root, &["switch", "-c", "feature"]);
    fs::write(&a, "feature a\n").unwrap();
    fs::write(&b, "feature b\n").unwrap();
    commit(&root, "feature");
    let spec = ReviewSpec::Compare("main...HEAD".into());
    let mut w = Workspace::open(&a).unwrap();
    w.layout_panes(101, 19);
    let source = w.active_pane();
    let request = w.show_review_diff(root.clone(), spec.clone(), Some((a.clone(), Visit::Row(1))));
    assert!(w.diff_tree_loading());
    apply(&mut w, request).await;
    let review = w.active_pane();
    assert_ne!(review, source);
    assert_eq!(path(&w), a);
    assert_eq!(viewer(&w).review_spec(), spec);
    let patch = viewer(&w).snapshot.as_ref().unwrap();
    assert_eq!(patch.rows[patch.buffer.cursor_line()].ordinal, Some(1));
    assert!(!viewer(&w).editable);
    w.handle(Input::Char('i'));
    assert!(w.message.contains("read-only"));
    w.handle(Input::Escape);

    w.handle(Input::Char(']'));
    let request = w.handle(Input::Char('f'));
    apply(&mut w, request).await;
    assert_eq!(path(&w), b);
    assert_eq!(added(viewer(&w).hunks()), ["feature b"]);
    w.handle(Input::Char('j'));
    let offset = viewer(&w).snapshot_position().1;
    assert!(offset > 0);
    fs::write(&b, "feature b v2\n").unwrap();
    commit(&root, "feature moves");
    w.refresh_review_diff(&root, &spec);
    let request = w.next_git_diff_update().unwrap();
    assert!(!w.diff_tree_loading());
    w.finish_git_diff(request.run().await);
    assert_eq!(w.active_pane(), review);
    assert_eq!(viewer(&w).review_spec(), spec);
    assert_eq!(path(&w), b);
    assert_eq!(viewer(&w).snapshot_position().1, offset);
    assert_eq!(added(viewer(&w).hunks()), ["feature b v2"]);

    w.handle(Input::Char('g'));
    w.handle(Input::Char('T'));
    assert_eq!(w.active_pane(), source);
    assert!(w.show_review_diff(root, spec, None).is_none());
    assert_eq!(w.active_pane(), review);
    assert_eq!(path(&w), b);
    assert_eq!(w.tab_count(), 2);
}

#[tokio::test]
async fn unseen_removal_in_the_current_region_opens_its_reader_and_keeps_the_file_editable() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let file = root.join("replacement");
    fs::write(&file, "old text\n").unwrap();
    commit(&root, "base");
    fs::write(&file, "new text\n").unwrap();

    let mut w = Workspace::new(crate::document::Document::from_text(""));
    w.layout_panes(82, 16);
    w.start_coverage(root, Scope::Diff(ReviewSpec::Unstaged), Vec::new());
    scan_coverage(&mut w, Instant::now()).await;
    open_coverage_review(&mut w).await;
    let live = w.active_document_id();
    assert_eq!(w.document.path(), Some(file.as_path()));
    assert_eq!(w.coverage_target(false), Some((file.clone(), 0)));
    w.handle(Input::Char(']'));
    let Some(Effect::GitDiff(request)) = w.handle(Input::Char('u')) else {
        panic!("expected a jump to the removed row, got {}", w.message);
    };
    w.finish_coverage_diff_jump(request.run().await);
    assert_eq!(w.active_document_id(), live);
    assert!(w.coverage_target(false).is_none());
    assert_eq!(w.diff_text().unwrap().document.line(0), "old text");
    for key in [
        Input::Char(':'),
        Input::Char('w'),
        Input::Char('q'),
        Input::Enter,
    ] {
        assert!(w.handle(key).is_none());
    }
    assert!(
        w.diff_text().is_some(),
        "rejected :wq must not dismiss the reader"
    );
    assert_eq!(w.document.snapshot().to_string(), "new text\n");

    for key in "v2ly".chars() {
        assert!(w.handle(Input::Char(key)).is_none());
    }
    assert_eq!(w.registers.get(None).unwrap().text(), "old");
    for key in "gf".chars() {
        assert!(w.handle(Input::Char(key)).is_none());
    }
    assert!(w.diff_text().is_none());
    assert_eq!(w.active_document_id(), live);
    w.handle(Input::Char('p'));
    assert_eq!(w.document.snapshot().to_string(), "noldew text\n");
    assert_eq!(fs::read_to_string(file).unwrap(), "new text\n");
}

#[tokio::test]
async fn unstaged_inspection_can_position_a_removed_row_without_editing() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let file: PathBuf = root.join("file");
    fs::write(&file, "keep\nold first\nold second\n").unwrap();
    commit(&root, "base");
    let mut w = Workspace::open(&file).unwrap();
    w.handle(Input::Char('2'));
    w.handle(Input::Char('j'));
    w.handle(Input::Char('d'));
    w.handle(Input::Char('d'));
    let request = w.show_review_diff(
        root,
        ReviewSpec::Unstaged,
        Some((file.clone(), Visit::Row(0))),
    );
    apply(&mut w, request).await;
    assert!(viewer(&w).editable);
    assert_eq!(w.document.path(), Some(file.as_path()));
    assert!(w.document.is_dirty());
    assert_eq!(removed(viewer(&w).hunks()), ["old second"]);
    let reader = w.diff_text().unwrap();
    let row = reader.cursor_line();
    assert_eq!(row, viewer(&w).hunks()[0].before.len());
    assert_eq!(
        reader
            .document
            .slice(reader.document.line_start(row)..reader.document.line_end(row)),
        "old second"
    );
    w.handle(Input::Escape);
    assert!(w.diff_text().is_none());
    w.handle(Input::Char('u'));
    assert_eq!(
        w.document.snapshot().to_string(),
        "keep\nold first\nold second\n"
    );
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "keep\nold first\nold second\n"
    );
}

#[tokio::test]
async fn generated_text_clipboard_yank_flashes_only_the_original_focused_patch() {
    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let [a, b] = [root.join("a"), root.join("b")];
    for file in [&a, &b] {
        fs::write(file, "old text\n").unwrap();
    }
    commit(&root, "base");
    fs::write(&a, "first patch\n").unwrap();
    fs::write(&b, "second patch\n").unwrap();
    git(&root, &["add", "--", "a", "b"]);

    let mut w = Workspace::open(&a).unwrap();
    w.layout_panes(82, 16);
    let request = w.show_review_diff(root, ReviewSpec::Staged, Some((a, Visit::Row(1))));
    apply(&mut w, request).await;
    let copy = |w: &mut Workspace| {
        assert!(w.handle(Input::Char(' ')).is_none());
        assert!(w.handle(Input::Char('y')).is_none());
        let Some(Effect::Clipboard { copy: Some(text) }) = w.handle(Input::Char('$')) else {
            panic!("expected a clipboard copy: {}", w.message);
        };
        assert_eq!(text, "first patch");
        assert!(w.diff_text().unwrap().yank_shape().is_none());
    };

    copy(&mut w);
    w.finish_clipboard(Err(std::io::Error::other("copy failed")));
    assert!(w.diff_text().unwrap().yank_shape().is_none());
    assert!(w.registers.get(None).is_none());

    copy(&mut w);
    w.finish_clipboard(Ok(None));
    let patch = w.diff_text().unwrap();
    let row = patch.cursor_line();
    let start = patch.document.line_start(row);
    let shape = patch.yank_shape().expect("successful clipboard yank pulse");
    assert!(shape.covers(row, start, 0, 1));
    assert!(!shape.covers(row - 1, start - 1, 0, 1));
    w.expire_yank(w.yank_deadline().unwrap());

    copy(&mut w);
    w.handle(Input::Control('h'));
    assert!(w.diff_tree_focused());
    w.finish_clipboard(Ok(None));
    assert!(w.diff_text().unwrap().yank_shape().is_none());
    w.handle(Input::Control('l'));
    assert!(!w.diff_tree_focused());
    assert!(w.diff_text().unwrap().yank_shape().is_none());

    copy(&mut w);
    let pane = w.active_pane();
    let document = w.active_document_id();
    w.handle(Input::Char(']'));
    let request = w.handle(Input::Char('f'));
    apply(&mut w, request).await;
    assert_eq!(path(&w), b);
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.active_document_id(), document);
    assert_eq!(w.diff_text().unwrap().document.revision(), 0);
    w.finish_clipboard(Ok(None));
    assert!(w.diff_text().unwrap().yank_shape().is_none());
}

#[tokio::test]
async fn staged_replacement_honors_explicit_split_without_reordering_patch_text() {
    use crate::{terminal_ui, theme::Theme, workspace::SearchWorker};
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
        layout::Position,
    };

    let repo = repo();
    let root = repo.path().canonicalize().unwrap();
    let file = root.join("replacement");
    fs::write(&file, "minus token first\nminus token second\n").unwrap();
    commit(&root, "base");
    fs::write(&file, "plus token first\nplus token second\n").unwrap();
    git(&root, &["add", "--", "replacement"]);

    let keys = |w: &mut Workspace, text: &str| {
        for key in text.chars() {
            assert!(w.handle(Input::Char(key)).is_none());
        }
    };
    let theme = Theme::default();
    let draw = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace| {
        terminal
            .draw(|frame| terminal_ui::render_with_theme(frame, w, &theme))
            .unwrap();
        terminal.backend_mut().get_cursor_position().unwrap()
    };
    let mut terminal = Terminal::new(TestBackend::new(120, 16)).unwrap();
    let mut w = Workspace::open(&file).unwrap();
    keys(&mut w, ":gitdiffall --staged --no-tree --side-by-side");
    let request = w.handle(Input::Enter);
    apply(&mut w, request).await;
    assert!(!viewer(&w).editable);
    assert!(!viewer(&w).snapshot_splits(16));

    keys(&mut w, "gg");
    let first = draw(&mut terminal, &mut w).y + 1;
    for (offset, line) in [
        "1 - minus token first",
        "2 - minus token second",
        "1 + plus token first",
        "2 + plus token second",
    ]
    .into_iter()
    .enumerate()
    {
        let (side, mut gap, foreground, background) = if offset < 2 {
            (
                0..59,
                60..120,
                theme.git.deleted,
                theme.git.deleted_background,
            )
        } else {
            (60..120, 0..59, theme.git.added, theme.git.added_background)
        };
        keys(&mut w, "j");
        let y = first + offset as u16;
        assert_eq!(
            draw(&mut terminal, &mut w),
            Position::new(side.start + 7, y)
        );
        let screen = terminal.backend().buffer();
        assert_eq!(screen[(side.start + 5, y)].fg, foreground.into());
        assert_eq!(screen[(side.end - 1, y)].bg, background.into());
        let text: String = side.map(|x| screen[(x, y)].symbol()).collect();
        assert_eq!(text.trim(), line);
        assert!(gap.all(|x| screen[(x, y)].symbol() == "╱"));
    }
    keys(&mut w, "2k");
    assert_eq!(draw(&mut terminal, &mut w), Position::new(7, first + 1));

    let mut search = SearchWorker::default();
    keys(&mut w, "gg");
    for input in "/token".chars().map(Input::Char).chain([Input::Enter]) {
        match w.handle(input) {
            Some(Effect::Search(request)) => {
                let mut next = Some(request);
                while let Some(request) = next {
                    next = w.finish_search(search.run(request));
                }
            }
            None => {}
            _ => panic!("expected only a local search"),
        }
    }
    assert_eq!(draw(&mut terminal, &mut w), Position::new(13, first));
    keys(&mut w, "2n");
    let added = Position::new(72, first + 2);
    assert_eq!(draw(&mut terminal, &mut w), added);
    assert_eq!(
        terminal.backend().buffer()[added].bg,
        theme.search_match.into()
    );
    keys(&mut w, "l");
    assert_eq!(
        draw(&mut terminal, &mut w),
        Position::new(added.x + 1, added.y)
    );
    keys(&mut w, "hN");
    assert_eq!(draw(&mut terminal, &mut w), Position::new(13, first + 1));
    keys(&mut w, "ggj4yy");
    assert_eq!(
        w.registers.get(None).unwrap().text(),
        "minus token first\nminus token second\nplus token first\nplus token second\n"
    );

    let mut auto = Workspace::open(&file).unwrap();
    keys(&mut auto, ":gitdiffall --staged --no-tree");
    let request = auto.handle(Input::Enter);
    apply(&mut auto, request).await;
    assert!(!viewer(&auto).snapshot_splits(120));
}
