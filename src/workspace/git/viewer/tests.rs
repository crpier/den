use super::{DiffHunk, ReviewSpec, review_files};
use crate::{
    editing::Input,
    workspace::{
        Effect, Workspace,
        coverage::{CoverageTick, Scope, diff::locate},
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
    assert_eq!(w.active_coverage().unwrap().totals(), (0, 3, 0, 2));

    w.handle(Input::Char(']'));
    let request = w.handle(Input::Char('f'));
    let Some(Effect::GitDiff(request)) = request else {
        panic!("expected the next changed file");
    };
    w.finish_coverage_diff_jump(request.run().await);
    assert_eq!(path(&w), settings);
    w.handle(Input::Char('j'));
    let offset = viewer(&w).offset;
    assert!(offset > 0);
    w.handle(Input::Char('g'));
    w.handle(Input::Char('T'));
    assert_eq!(w.active_pane(), source);
    w.resume_coverage(id);
    assert!(w.next_coverage_open().is_none());
    assert_eq!(w.active_pane(), review);
    assert_eq!(path(&w), settings);
    assert_eq!(viewer(&w).offset, offset);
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
    let request = w.show_review_diff(root.clone(), spec.clone(), Some((a.clone(), 1)));
    assert!(w.diff_tree_loading());
    apply(&mut w, request).await;
    let review = w.active_pane();
    assert_ne!(review, source);
    assert_eq!(path(&w), a);
    assert_eq!(viewer(&w).review_spec(), spec);
    assert_eq!(
        (viewer(&w).hunk, viewer(&w).offset),
        locate(viewer(&w).hunks(), 1, false).unwrap()
    );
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
    let offset = viewer(&w).offset;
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
    assert_eq!(viewer(&w).offset, offset);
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
    let request = w.show_review_diff(root, ReviewSpec::Unstaged, Some((file.clone(), 0)));
    apply(&mut w, request).await;
    assert!(!viewer(&w).editable);
    assert!(viewer(&w).data.selected.as_ref().unwrap().live);
    assert_eq!(removed(viewer(&w).hunks()), ["old second"]);
    assert_eq!(viewer(&w).offset, 1 + viewer(&w).hunks()[0].before.len());
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        "keep\nold first\nold second\n"
    );
}
