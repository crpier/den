use den::{
    editing::Input,
    terminal_ui,
    workspace::{Effect, Workspace},
};
use ratatui::{Terminal, backend::TestBackend};
use std::{fs, path::Path, process::Command, time::Instant};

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

fn commit(root: &Path, message: &str) {
    git(root, &["add", "--all"]);
    git(
        root,
        &[
            "-c",
            "user.name=Review Tests",
            "-c",
            "user.email=review-tests@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            message,
        ],
    );
}

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for key in text.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            _ => Input::Char(key),
        };
        if let Some(next) = w.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn frame(w: &mut Workspace) -> String {
    let mut terminal = Terminal::new(TestBackend::new(101, 19)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, w))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

async fn explore_commit(w: &mut Workspace, revision: &str) {
    assert!(keys(w, " xx").is_none());
    assert!(w.coverage_menu_open());
    assert!(keys(w, &format!("single commit\n{revision}\n")).is_none());
    assert!(!w.coverage_menu_open());
    let now = Instant::now();
    let (scan, _) = w.next_coverage_scan(now);
    w.finish_coverage_scan(scan.unwrap().run().await, now);
    let Some(Effect::GitDiff(open)) = w.next_coverage_open() else {
        panic!("expected a commit review: {}", w.message);
    };
    w.finish_git_diff(open.run().await);
}

#[tokio::test]
async fn commit_entered_as_head_remains_the_same_review_after_head_moves() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-qb", "main"]);
    let path = root.join("sample.txt");
    fs::write(&path, "root_commit_contents\n").unwrap();
    commit(root, "root");
    let mut w = Workspace::open(&path).unwrap();
    explore_commit(&mut w, "HEAD").await;
    let review = w.active_pane();
    let screen = frame(&mut w);
    assert!(
        screen.contains("Commit changes") && screen.contains("root_commit_contents"),
        "{screen}"
    );
    assert!(!screen.contains("Staged changes"), "{screen}");

    fs::write(&path, "new_head_contents\n").unwrap();
    commit(root, "advance HEAD");
    let Some(Effect::GitDiff(refresh)) = keys(&mut w, ":gitdiffrefresh\n") else {
        panic!("expected a review refresh: {}", w.message);
    };
    w.finish_git_diff(refresh.run().await);
    assert_eq!(w.active_pane(), review);
    let screen = frame(&mut w);
    assert!(screen.contains("root_commit_contents"), "{screen}");
    assert!(!screen.contains("new_head_contents"), "{screen}");
}

#[tokio::test]
async fn commit_snapshot_can_be_yanked_but_only_its_working_file_can_be_edited() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-qb", "main"]);
    let path = root.join("sample.txt");
    fs::write(&path, "historical first\nhistorical second\n").unwrap();
    commit(root, "historical");
    let index = fs::read(root.join(".git/index")).unwrap();
    fs::write(&path, "working copy\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_document_id();
    keys(&mut w, "iunsaved \x1b");
    explore_commit(&mut w, "HEAD").await;
    let screen = frame(&mut w);
    assert!(screen.contains("historical second") && !screen.contains("working copy"));
    assert_ne!(w.active_document_id(), source);
    // The projected hunk header is a motion stop before the two text rows.
    assert!(keys(&mut w, "gg2jwviwy").is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "second");
    assert!(keys(&mut w, "dd:w\ng.").is_none());
    assert!(keys(&mut w, ":%s/historical/working/g\n").is_none());
    assert_eq!(w.message, "Comparison text is read-only");
    w.handle(Input::Control('c'));
    let export = root.join("unexpected.txt");
    assert!(keys(&mut w, &format!(":w {}\n", export.display())).is_none());
    assert_eq!(w.message, "Comparison is read-only");
    assert!(!export.exists());
    assert!(frame(&mut w).contains("historical second"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "working copy\n");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);

    match keys(&mut w, "gf") {
        Some(Effect::Open(request)) => w.finish_open(request.read(None)),
        None => {} // The already-open working file may be focused directly.
        _ => panic!("expected gf to open the corresponding local file"),
    }
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.document.snapshot().to_string(), "unsaved working copy\n");
    keys(&mut w, "gg0iEDITED \x1b");
    assert_eq!(
        w.document.snapshot().to_string(),
        "EDITED unsaved working copy\n"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "working copy\n");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn gf_from_a_commit_snapshot_does_not_open_a_missing_path_for_creation() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-qb", "main"]);
    let anchor = root.join("anchor.txt");
    fs::write(&anchor, "unrelated working file\n").unwrap();
    commit(root, "anchor");
    let path = root.join("missing.txt");
    fs::write(&path, "only in the commit\n").unwrap();
    commit(root, "add file");
    fs::remove_file(&path).unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut w = Workspace::open(&anchor).unwrap();
    explore_commit(&mut w, "HEAD").await;
    let review = w.active_pane();
    let snapshot = w.active_document_id();
    assert!(frame(&mut w).contains("only in the commit"));
    w.message.clear();
    match keys(&mut w, "gf") {
        Some(Effect::Open(request)) => w.finish_open(request.read(None)),
        None => {}
        _ => panic!("unexpected effect from gf"),
    }
    assert_eq!(w.active_pane(), review);
    assert_eq!(w.active_document_id(), snapshot);
    assert!(!path.exists());
    let message = w.message.to_lowercase();
    assert!(
        message.contains("missing")
            || message.contains("does not exist")
            || message.contains("no working")
            || message.contains("not found")
            || message.contains("no such file"),
        "gf should report the missing working file: {}",
        w.message
    );
    // The error toast can cover the text until the next input. Navigate from
    // the header and yank the historical row to prove the review still works.
    assert!(keys(&mut w, "ggjy$").is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "only in the commit");
    assert!(frame(&mut w).contains("only in the commit"));
    assert!(keys(&mut w, ":w\n").is_none());
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(anchor).unwrap(),
        "unrelated working file\n"
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}
