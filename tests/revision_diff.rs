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

#[tokio::test]
async fn commit_entered_as_head_remains_the_same_review_after_head_moves() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-qb", "main"]);
    let path = root.join("sample.txt");
    fs::write(&path, "root_commit_contents\n").unwrap();
    commit(root, "root");
    let mut w = Workspace::open(&path).unwrap();
    assert!(keys(&mut w, " xx").is_none());
    assert!(w.coverage_menu_open());
    assert!(keys(&mut w, "single commit\nHEAD\n").is_none());
    assert!(!w.coverage_menu_open());
    let now = Instant::now();
    let (scan, _) = w.next_coverage_scan(now);
    w.finish_coverage_scan(scan.unwrap().run().await, now);
    let Some(Effect::GitDiff(open)) = w.next_coverage_open() else {
        panic!("expected a commit review: {}", w.message);
    };
    w.finish_git_diff(open.run().await);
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
