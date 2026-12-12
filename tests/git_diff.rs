use den::{
    document::Document,
    editing::{Input, Mode},
    terminal_ui,
    workspace::{DiffRequest, Effect, SearchWorker, Workspace},
};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
    layout::Position,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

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

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    git(&root, &["init", "-q"]);
    fs::create_dir(root.join("src")).unwrap();
    for (name, text) in [
        (
            "src/price.txt",
            "original_price\na\nb\nc\nd\ne\noriginal_fee\n",
        ),
        ("src/other.txt", "other_original\n"),
        ("deleted.txt", "deleted original\n"),
        ("staged-only.txt", "staged original\n"),
        (".gitignore", "ignored.txt\n"),
    ] {
        fs::write(root.join(name), text).unwrap();
    }
    git(&root, &["add", "."]);
    git(
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    fs::write(
        root.join("src/price.txt"),
        "staged_price\na\nb\nc\nd\ne\noriginal_fee\n",
    )
    .unwrap();
    fs::write(root.join("staged-only.txt"), "already staged\n").unwrap();
    git(&root, &["add", "src/price.txt", "staged-only.txt"]);
    (dir, root)
}

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for ch in text.chars() {
        if let Some(next) = w.handle(match ch {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            _ => Input::Char(ch),
        }) {
            assert!(effect.replace(next).is_none(), "unexpected second effect");
        }
    }
    effect
}

fn open_file(w: &mut Workspace, path: &Path) {
    let Some(Effect::Open(request)) = keys(w, &format!(":e {}\n", path.display())) else {
        panic!("expected file open: {}", w.message)
    };
    w.finish_open(request.read(None));
}

fn request(w: &mut Workspace, text: &str) -> DiffRequest {
    let Some(Effect::GitDiff(request)) = keys(w, text) else {
        panic!("expected Git diff request: {}", w.message)
    };
    request
}

async fn diff(w: &mut Workspace, text: &str) {
    let request = request(w, text);
    w.finish_git_diff(request.run().await);
}

fn frame(w: &mut Workspace, width: u16, height: u16) -> String {
    frame_with_cursor(w, width, height).0
}

fn frame_with_cursor(w: &mut Workspace, width: u16, height: u16) -> (String, Position) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, w))
        .unwrap();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    (text, cursor)
}

#[tokio::test]
async fn sidebar_counts_use_live_patch_rows_and_omit_unavailable_totals() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::remove_file(root.join("deleted.txt")).unwrap();
    fs::write(root.join("new.txt"), "first\r\nlast").unwrap();
    fs::write(root.join("binary.txt"), b"not\0text").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "ccupdated\x1b");
    diff(&mut w, ":gitdiffall --unified\n").await;
    let screen = frame(&mut w, 139, 20);
    for (name, counts) in [
        ("src/price.txt", "+1 −1"),
        ("deleted.txt", "+0 −1"),
        ("new.txt", "+2 −0"),
    ] {
        let row = screen
            .lines()
            .filter_map(|line| line.split_once('│').map(|(sidebar, _)| sidebar))
            .find(|line| line.contains(name))
            .unwrap();
        assert!(row.contains(counts), "{row}");
    }
    let binary = screen
        .lines()
        .find(|line| line.contains("binary.txt"))
        .unwrap();
    assert!(!binary.contains('−'));
    assert!(!screen.contains("staged-only.txt"));
    w.handle(Input::Control('l'));
    keys(&mut w, "one more\x1b");
    let update = w.next_git_diff_update().unwrap();
    w.finish_git_diff(update.run().await);
    let screen = frame(&mut w, 139, 20);
    assert!(
        screen
            .lines()
            .any(|line| line.contains("src/price.txt") && line.contains("+2 −1"))
    );
}

#[tokio::test]
async fn exact_rename_pairs_paths_and_preserves_its_baseline_after_an_edit() {
    let (_dir, root) = fixture();
    let old = root.join("deleted.txt");
    let new = root.join("moved.txt");
    fs::rename(old, &new).unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut w = Workspace::open(&root.join("src/price.txt")).unwrap();
    diff(&mut w, ":gitdiffall --here --unified\n").await;
    assert_eq!(w.document.path(), Some(new.as_path()));
    let text = frame(&mut w, 139, 20);
    assert!(text.contains("Rename · deleted.txt → moved.txt"));
    assert!(
        text.lines()
            .any(|line| line.contains("moved.txt") && line.contains("+0 −0"))
    );
    w.handle(Input::Control('l'));
    keys(&mut w, "ccdifferent\x1b");
    let update = w.next_git_diff_update().unwrap();
    w.finish_git_diff(update.run().await);
    let text = frame(&mut w, 139, 20);
    assert!(text.contains("deleted original") && text.contains("different"));
    assert!(
        text.lines()
            .any(|line| line.contains("moved.txt") && line.contains("+1 −1"))
    );
    assert!(keys(&mut w, "g,").is_none());
    assert!(w.document.snapshot().to_string().contains("different"));
    assert_eq!(fs::read(&new).unwrap(), b"deleted original\n");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn ambiguous_rename_candidates_stay_separate() {
    let (_dir, root) = fixture();
    fs::rename(root.join("deleted.txt"), root.join("copy-a.txt")).unwrap();
    fs::copy(root.join("copy-a.txt"), root.join("copy-b.txt")).unwrap();
    let mut w = Workspace::open(&root.join("copy-a.txt")).unwrap();
    diff(&mut w, ":gitdiffall --unified\n").await;
    let screen = frame(&mut w, 139, 20);
    assert!(!screen.contains("Rename ·"));
    for (name, counts) in [
        ("copy-a.txt", "+1 −0"),
        ("copy-b.txt", "+1 −0"),
        ("deleted.txt", "+0 −1"),
    ] {
        assert!(
            screen
                .lines()
                .any(|line| line.contains(name) && line.contains(counts))
        );
    }
}

#[tokio::test]
async fn conflict_comparison_switches_stages_and_never_edits_or_stages() {
    let (_dir, root) = fixture();
    let path = root.join("conflict.txt");
    fs::write(&path, "base line\n").unwrap();
    git(&root, &["add", "conflict.txt"]);
    let commit = |message| {
        git(
            &root,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                message,
            ],
        )
    };
    commit("base");
    git(&root, &["branch", "ours-fixture"]);
    git(&root, &["switch", "-qc", "theirs-fixture"]);
    fs::write(&path, "their line\n").unwrap();
    let added = root.join("both-added.txt");
    fs::write(&added, "their addition\n").unwrap();
    git(&root, &["add", "conflict.txt", "both-added.txt"]);
    commit("theirs");
    git(&root, &["switch", "-q", "ours-fixture"]);
    fs::write(&path, "our line\n").unwrap();
    fs::write(&added, "our addition\n").unwrap();
    git(&root, &["add", "conflict.txt", "both-added.txt"]);
    commit("ours");
    let merge = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "merge",
            "theirs-fixture",
        ])
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(merge.status.code(), Some(1));
    let index = fs::read(root.join(".git/index")).unwrap();
    let disk = fs::read(&path).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "iLIVE_CONFLICT\x1b");
    let original = w.active_document_id();
    diff(&mut w, ":gitdiffall --here --unified\n").await;
    w.handle(Input::Control('l'));
    assert_ne!(w.active_document_id(), original);
    let text = frame(&mut w, 139, 22);
    assert!(
        text.contains("Conflict: Ours")
            && text.contains("read-only")
            && text.contains("LIVE_CONFLICT")
    );
    let canceled = request(&mut w, ":diffbase\n");
    w.handle(Input::Escape);
    w.finish_git_diff(canceled.run().await);
    assert!(frame(&mut w, 139, 22).contains("Conflict: Ours"));
    diff(&mut w, ":diffbase\n").await;
    let text = frame(&mut w, 139, 22);
    assert!(text.contains("Conflict: Base") && text.contains("base line"));
    diff(&mut w, ":difftheirs\n").await;
    assert!(frame(&mut w, 139, 22).contains("Conflict: Theirs"));
    assert!(keys(&mut w, "dd:w\ng.").is_none());
    assert!(keys(&mut w, ":q\n").is_none());
    assert_eq!(w.active_document_id(), original);
    assert!(w.document.snapshot().to_string().contains("LIVE_CONFLICT"));
    assert_eq!(fs::read(path).unwrap(), disk);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);

    let mut w = Workspace::open(&added).unwrap();
    diff(&mut w, ":gitdiff --side-by-side\n").await;
    diff(&mut w, ":diffbase\n").await;
    let text = frame(&mut w, 139, 22);
    assert!(text.contains("Conflict: Base (absent)") && text.contains("our addition"));
    diff(&mut w, ":diffours\n").await;
    assert!(frame(&mut w, 139, 22).contains("Conflict: Ours"));
}

#[tokio::test]
async fn current_file_compares_index_with_unsaved_text_and_keeps_hunk_on_resize() {
    let (_dir, root) = fixture();
    let current = root.join("src/price.txt");
    let mut w = Workspace::open(&current).unwrap();
    let original = w.active_pane();
    let document = w.active_document_id();
    keys(&mut w, "0cwlive_price\x1bG0cwlive_fee\x1b");
    let before = fs::read(root.join(".git/index")).unwrap();
    diff(&mut w, ":gitdiff\n").await;
    assert_eq!(w.tab_count(), 2);
    assert_eq!(w.active_document_id(), document);
    assert_eq!(w.document.path(), Some(current.as_path()));
    let wide = frame(&mut w, 140, 20);
    assert!(wide.contains("Index · src/price.txt") && wide.contains("Live buffer · src/price.txt"));
    assert!(wide.contains("staged_price") && wide.contains("live_price"));
    assert!(!wide.contains("original_price") && !wide.contains("Changes"));
    keys(&mut w, "]c");
    let narrow = frame(&mut w, 80, 16);
    assert!(narrow.contains("Index → Live buffer") && narrow.contains("live_fee"));
    assert_eq!(w.cursor_line(), 7);
    keys(&mut w, "[c");
    assert_eq!(w.cursor_line(), 0);
    keys(&mut w, "iEDITED_\x1b");
    let update = w
        .next_git_diff_update()
        .expect("unsaved edit should refresh the comparison");
    w.finish_git_diff(update.run().await);
    let narrow = frame(&mut w, 80, 16);
    assert!(narrow.contains("EDITED_live_price"));
    assert!(
        narrow.contains("staged_price"),
        "removed text should remain visible"
    );
    assert!(
        !w.document.snapshot().to_string().contains("staged_price"),
        "removed text is not in the buffer"
    );
    keys(&mut w, ":q\n");
    assert_eq!(w.tab_count(), 1);
    assert_eq!(w.active_pane(), original);
    assert!(w.document.is_dirty());
    assert!(
        w.document
            .snapshot()
            .to_string()
            .contains("EDITED_live_price")
    );
    keys(&mut w, "u");
    assert!(!w.document.snapshot().to_string().contains("EDITED_"));
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), before);
    assert!(
        fs::read_to_string(current)
            .unwrap()
            .contains("original_fee")
    );
}

#[tokio::test]
async fn repo_tree_matches_unstaged_scope_and_directional_focus_selects_in_place() {
    let (_dir, root) = fixture();
    fs::remove_file(root.join("deleted.txt")).unwrap();
    fs::write(root.join("ignored.txt"), "ignored\n").unwrap();
    fs::write(root.join("new.txt"), "new untracked\n").unwrap();
    let mut w = Workspace::open(&root.join("src/other.txt")).unwrap();
    keys(&mut w, "iUNSAVED_\x1b");
    open_file(&mut w, &root.join("staged-only.txt"));
    diff(&mut w, " gd").await;
    let pane = w.active_pane();
    let screen = frame(&mut w, 139, 20);
    assert!(
        screen.contains("Changes") && screen.contains("deleted.txt") && screen.contains("new.txt")
    );
    let tree: Vec<_> = screen
        .lines()
        .map(|row| row.chars().take(34).collect::<String>())
        .collect();
    assert!(tree.iter().any(|row| row.contains("src/other.txt")));
    assert!(
        !tree
            .iter()
            .any(|row| row.split_whitespace().any(|word| word == "src"))
    );
    assert!(screen.contains("Working tree · deleted.txt"));
    assert!(!screen.contains("ignored.txt"));
    assert!(
        !screen
            .lines()
            .skip(1)
            .any(|row| row.contains("staged-only.txt"))
    );
    w.handle(Input::Control('l'));
    keys(&mut w, "j");
    w.handle(Input::Control('h'));
    keys(&mut w, "G");
    diff(&mut w, "\n").await;
    let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
    assert!(screen.contains("UNSAVED_other_original"));
    assert!(caret.x > 34, "opening a file should focus the comparison");
    w.handle(Input::Control('h'));
    keys(&mut w, "gg");
    diff(&mut w, "\n").await;
    let screen = frame(&mut w, 139, 20);
    assert!(screen.contains("Working tree · deleted.txt") && screen.contains("deleted original"));
    assert!(
        keys(&mut w, "\n").is_none(),
        "Enter belongs to the read-only comparison, not the tree"
    );
    assert!(screen.contains('╱'));
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.tab_count(), 2);
    assert!(w.document.path().is_none());
    assert!(!root.join("deleted.txt").exists());
    w.handle(Input::Control('h'));
    keys(&mut w, "j");
    let pending = request(&mut w, "\n");
    assert!(frame_with_cursor(&mut w, 139, 20).1.x < 34);
    w.handle(Input::Escape);
    w.finish_git_diff(pending.run().await);
    assert!(w.document.path().is_none());
    assert!(frame_with_cursor(&mut w, 139, 20).1.x < 34);
    diff(&mut w, "\n").await;
    assert_eq!(w.document.path(), Some(root.join("new.txt").as_path()));
    let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
    assert!(screen.contains("new untracked"));
    assert!(caret.x > 34);
    fs::remove_file(root.join("new.txt")).unwrap();
    w.handle(Input::Control('h'));
    diff(&mut w, ":gitdiffrefresh\n").await;
    assert!(
        frame(&mut w, 139, 20).contains("new untracked"),
        "the live file buffer takes precedence over disk"
    );
    assert!(
        !root.join("new.txt").exists(),
        "viewing must not recreate a file"
    );
}

#[tokio::test]
async fn unstaged_exploration_edits_and_saves_the_already_open_file_buffer() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let disk = fs::read_to_string(&path).unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_document_id();
    keys(&mut w, "ccworking price\x1b");
    let unsaved = "working price\na\nb\nc\nd\ne\noriginal_fee\n";

    assert!(keys(&mut w, " xxNew · Unstaged changes\n").is_none());
    let now = Instant::now();
    let (scan, _) = w.next_coverage_scan(now);
    w.finish_coverage_scan(scan.unwrap().run().await, now);
    let Some(Effect::GitDiff(open)) = w.next_coverage_open() else {
        panic!("expected unstaged exploration to open: {}", w.message);
    };
    w.finish_git_diff(open.run().await);
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.document.snapshot().to_string(), unsaved);

    keys(&mut w, "gg0wiNEW_\x1b");
    assert_eq!(
        w.document.snapshot().to_string(),
        "working NEW_price\na\nb\nc\nd\ne\noriginal_fee\n"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), disk);
    keys(&mut w, "u");
    assert_eq!(w.document.snapshot().to_string(), unsaved);
    let Some(Effect::Save {
        request,
        quit_after,
    }) = keys(&mut w, ":w\n")
    else {
        panic!("expected ordinary file save: {}", w.message);
    };
    w.finish_pane_save(source, w.active_pane(), request.write(), quit_after);
    assert_eq!(fs::read_to_string(&path).unwrap(), unsaved);
    assert!(!w.document.is_dirty());
    keys(&mut w, ":q\n");
    assert_eq!(w.active_document_id(), source);
    keys(&mut w, "u");
    assert_eq!(w.document.snapshot().to_string(), disk);
    assert_eq!(fs::read_to_string(path).unwrap(), unsaved);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn gitdiffall_opens_with_the_working_file_focused_and_changes_visible() {
    for options in [":gitdiffall\n", ":gitdiffall --here\n"] {
        let (_dir, root) = fixture();
        let current = root.join("src/price.txt");
        fs::write(&current, "working change\n").unwrap();
        fs::write(root.join("another.txt"), "another\n").unwrap();
        let mut w = Workspace::open(&current).unwrap();
        diff(&mut w, options).await;
        let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
        assert!(screen.contains("Changes") && screen.contains("another.txt"));
        assert!(caret.x > 34, "the caret belongs in the comparison");
        assert_eq!(w.document.path(), Some(current.as_path()));
        keys(&mut w, "0i!\x1b");
        assert_eq!(w.document.snapshot().to_string(), "!working change\n");
        w.handle(Input::Control('h'));
        assert!(frame_with_cursor(&mut w, 139, 20).1.x < 34);
        w.handle(Input::Control('l'));
        assert!(frame_with_cursor(&mut w, 139, 20).1.x > 34);
    }
}

#[tokio::test]
async fn changes_tree_keys_do_not_act_on_the_comparison_buffer() {
    let (_dir, root) = fixture();
    let current = root.join("src/price.txt");
    fs::write(&current, "other.txt\n").unwrap();
    fs::write(root.join("another.txt"), "another\n").unwrap();
    let mut w = Workspace::open(&current).unwrap();
    diff(&mut w, ":gitdiffall --here\n").await;
    frame(&mut w, 139, 20);
    w.handle(Input::Control('h'));
    let check = |w: &mut Workspace, name: &str| {
        let (screen, caret) = frame_with_cursor(w, 139, 20);
        assert!(caret.x < 34);
        assert!(screen.lines().nth(caret.y as usize).unwrap().contains(name));
    };
    assert!(keys(&mut w, "gggF").is_none());
    check(&mut w, "another.txt");
    assert!(keys(&mut w, "gf").is_none());
    check(&mut w, "price.txt");
    for input in ["]q", "gqdd"] {
        assert!(keys(&mut w, input).is_none());
        assert_eq!(w.document.snapshot().to_string(), "other.txt\n");
        check(&mut w, "price.txt");
    }
}

#[tokio::test]
async fn document_commands_follow_focus_without_changing_the_compared_file_identity() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let other_path = root.join("unexpected.txt");
    let disk = "working_price\na\nb\nc\nd\ne\noriginal_fee\n";
    fs::write(&path, disk).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let id = w.active_document_id();
    diff(&mut w, ":gitdiffall --here\n").await;
    w.layout_panes(139, 20);

    w.handle(Input::Control('h'));
    assert_eq!(w.active_document_id(), id);
    assert!(keys(&mut w, ":%s/working_price/changed_price/g\n").is_none());
    assert_eq!(w.message, "Comparison text is read-only");
    w.handle(Input::Control('c'));
    assert!(keys(&mut w, &format!(":w {}\n", other_path.display())).is_none());
    assert_eq!(w.message, "Changed-file tree is read-only");
    assert!(!w.document.is_dirty());

    w.handle(Input::Control('l'));
    assert_eq!(w.active_document_id(), id);
    keys(&mut w, "g/g/");
    assert!(keys(&mut w, ":%s/working_price/changed_price/g\n").is_none());
    assert_eq!(w.message, "Comparison is read-only");
    keys(&mut w, "\x1b");
    assert_eq!(w.document.snapshot().to_string(), disk);
    assert!(!other_path.exists());

    keys(&mut w, ":");
    let Some(Effect::Search(scan)) =
        w.handle(Input::Paste("%s/working_price/changed_price/g".into()))
    else {
        panic!(
            "expected substitution to scan the working file: {}",
            w.message
        );
    };
    assert!(keys(&mut w, "\n").is_none());
    w.finish_search(SearchWorker::default().run(scan));
    assert_eq!(w.active_document_id(), id);
    let changed = disk.replace("working_price", "changed_price");
    assert_eq!(w.document.snapshot().to_string(), changed);
    assert_eq!(fs::read_to_string(&path).unwrap(), disk);
    let Some(Effect::Save {
        request,
        quit_after,
    }) = keys(&mut w, ":w\n")
    else {
        panic!("expected an ordinary file save: {}", w.message);
    };
    w.finish_pane_save(id, w.active_pane(), request.write(), quit_after);
    assert_eq!(fs::read_to_string(path).unwrap(), changed);
}

#[tokio::test]
async fn changes_tree_counts_and_page_sizes_move_only_its_caret() {
    let (_dir, root) = fixture();
    for i in 1..=40 {
        fs::write(root.join(format!("row-{i:02}.txt")), "new\n").unwrap();
    }
    let mut w = Workspace::open(&root.join("row-01.txt")).unwrap();
    diff(&mut w, ":gitdiffall\n").await;
    frame(&mut w, 139, 15);
    w.handle(Input::Control('h'));
    let document = w.active_document_id();
    let working = (w.view.cursor, w.view.top_line, w.document.revision());

    let labels = (1..=40)
        .map(|row| format!("row-{row:02}.txt"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut editor = Workspace::new(Document::from_text(&labels));
    let counted = "2G10Gzz3"
        .chars()
        .map(Input::Char)
        .chain([Input::Control('d'), Input::Control('u')]);
    let resized = [Input::Control('d')]
        .into_iter()
        .chain("gg2".chars().map(Input::Char))
        .chain([Input::Control('f')]);
    for (height, sequence) in [(15, counted.collect::<Vec<_>>()), (7, resized.collect())] {
        // The tab row, status line and Changes heading are not text rows.
        editor.layout_panes(139, height - 3);
        frame(&mut w, 139, height);
        for input in sequence {
            assert!(editor.handle(input.clone()).is_none());
            assert!(w.handle(input.clone()).is_none());
            let row = editor.cursor_line() + 1;
            let (screen, caret) = frame_with_cursor(&mut w, 139, height);
            assert!(caret.x < 34);
            assert_eq!(
                usize::from(caret.y),
                2 + editor.cursor_line() - editor.view.top_line
            );
            assert!(
                screen
                    .lines()
                    .nth(caret.y as usize)
                    .unwrap()
                    .contains(&format!("row-{row:02}.txt")),
                "expected row {row} after {input:?}:\n{screen}"
            );
        }
    }
    assert_eq!(w.active_document_id(), document);
    assert_eq!(
        (w.view.cursor, w.view.top_line, w.document.revision()),
        working
    );
}

#[tokio::test]
async fn changes_tree_enter_cannot_land_after_the_rows_are_hidden() {
    let (_dir, root) = fixture();
    let current = root.join("src/price.txt");
    fs::write(root.join("added.txt"), "added\n").unwrap();
    let mut w = Workspace::open(&current).unwrap();
    keys(&mut w, "i!\x1b");
    diff(&mut w, ":gitdiffall --here\n").await;
    w.layout_panes(139, 18);
    w.handle(Input::Control('h'));
    for (width, height) in [(23, 18), (139, 1)] {
        w.layout_panes(139, 18);
        keys(&mut w, "gg");
        let pending = request(&mut w, "\n");
        w.layout_panes(width, height);
        w.finish_git_diff(pending.run().await);
        assert_eq!(w.document.path(), Some(current.as_path()));
        assert!(frame_with_cursor(&mut w, 139, 20).1.x < 34);
    }
    diff(&mut w, "\n").await;
    assert_eq!(w.document.path(), Some(root.join("added.txt").as_path()));
    assert!(frame_with_cursor(&mut w, 139, 20).1.x > 34);
}

#[tokio::test]
async fn changes_tree_reload_rescans_without_switching_the_comparison() {
    for options in [":gitdiffall --here\n", ":gitdiff --here --tree\n"] {
        let (_dir, root) = fixture();
        let current = root.join("src/price.txt");
        fs::write(&current, "working change\n").unwrap();
        fs::write(root.join("another.txt"), "another\n").unwrap();
        let mut w = Workspace::open(&current).unwrap();
        diff(&mut w, options).await;
        frame(&mut w, 139, 20);
        w.handle(Input::Control('h'));
        keys(&mut w, "/another\n");
        let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
        assert!(
            screen
                .lines()
                .nth(caret.y as usize)
                .unwrap()
                .contains("another.txt")
        );
        let id = w.active_document_id();
        git(&root, &["add", "src/price.txt"]);
        fs::write(root.join("new.txt"), "new\n").unwrap();
        let reload = request(&mut w, ":gitdiffrefresh\n");
        assert!(w.diff_tree_loading());
        assert!(keys(&mut w, "dd").is_none());
        w.finish_git_diff(reload.run().await);
        assert!(w.message.contains("current file is no longer listed"));
        let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
        assert!(caret.x < 34);
        assert!(
            screen
                .lines()
                .nth(caret.y as usize)
                .unwrap()
                .contains("another.txt")
        );
        assert!(screen.contains("new.txt"));
        assert_eq!(w.active_document_id(), id);
        assert_eq!(w.document.snapshot().to_string(), "working change\n");
    }
}

#[tokio::test]
async fn hierarchical_changes_reload_keeps_a_visible_directory_highlight() {
    let (_dir, root) = fixture();
    let current = root.join("src/price.txt");
    let mut w = Workspace::open(&current).unwrap();
    keys(&mut w, "i!\x1b");
    diff(&mut w, ":gitdiff --here --tree\n").await;
    frame(&mut w, 139, 20);
    w.handle(Input::Control('h'));
    keys(&mut w, "gg");
    let check = |w: &mut Workspace| {
        let (screen, caret) = frame_with_cursor(w, 139, 20);
        assert!(caret.x < 34);
        let row: String = screen
            .lines()
            .nth(caret.y as usize)
            .unwrap()
            .chars()
            .take(34)
            .collect();
        assert!(row.contains("src") && !row.contains("price.txt"), "{row}");
    };
    check(&mut w);
    diff(&mut w, ":gitdiffrefresh\n").await;
    check(&mut w);
    assert!(
        keys(&mut w, "\n").is_none(),
        "Enter toggles the directory without opening a file"
    );
    check(&mut w);
    assert_eq!(w.document.path(), Some(current.as_path()));
}

#[tokio::test]
async fn hierarchical_changes_distinguishes_a_deleted_file_from_its_replacement_directory() {
    let (_dir, root) = fixture();
    let path = root.join("swap");
    fs::write(&path, "removed file\n").unwrap();
    git(&root, &["add", "swap"]);
    git(
        &root,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "tracked swap",
        ],
    );
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("nested.txt"), "new nested file\n").unwrap();
    let current = root.join("src/price.txt");
    let mut w = Workspace::open(&current).unwrap();
    keys(&mut w, "i!\x1b");
    diff(&mut w, ":gitdiff --here --tree\n").await;
    frame(&mut w, 139, 20);
    w.handle(Input::Control('h'));
    let caret_row = |w: &mut Workspace| -> String {
        let (screen, caret) = frame_with_cursor(w, 139, 20);
        assert!(caret.x < 34);
        screen
            .lines()
            .nth(caret.y as usize)
            .unwrap()
            .chars()
            .take(34)
            .collect()
    };
    keys(&mut w, "/swap\n");
    if caret_row(&mut w).contains('-') {
        keys(&mut w, "n");
    }
    let directory = caret_row(&mut w);
    assert!(
        directory.contains("swap") && !directory.contains('-'),
        "{directory}"
    );
    keys(&mut w, "/unmatched\x1b");
    w.handle(Input::Control('c'));
    assert_eq!(caret_row(&mut w), directory);
    diff(&mut w, ":gitdiffrefresh\n").await;
    assert_eq!(caret_row(&mut w), directory);
    assert!(keys(&mut w, "\n").is_none());
    assert!(frame(&mut w, 139, 20).contains("nested.txt"));
    assert!(!caret_row(&mut w).contains('-'));
    assert_eq!(w.document.path(), Some(current.as_path()));
}

#[tokio::test]
async fn comparison_jumps_changed_files_in_list_order_without_moving_focus() {
    let (_dir, root) = fixture();
    fs::create_dir(root.join("another")).unwrap();
    fs::write(root.join("another/other.txt"), "fresh file\n").unwrap();
    fs::remove_file(root.join("deleted.txt")).unwrap();
    let original = root.join("src/other.txt");
    let mut w = Workspace::open(&original).unwrap();
    keys(&mut w, "iUNSAVED_\x1b");
    diff(&mut w, ":gitdiffall\n").await;
    let pane = w.active_pane();
    let screen = frame(&mut w, 140, 18);
    assert!(screen.contains("another/other.txt") && screen.contains("src/other.txt"));
    w.handle(Input::Control('l'));
    assert!(keys(&mut w, "]f").is_none());
    assert_eq!(w.message, "No next changed file");
    let canceled = request(&mut w, "2[f");
    assert!(w.diff_tree_loading());
    assert!(keys(&mut w, "dd").is_none());
    w.handle(Input::Escape);
    w.finish_git_diff(canceled.run().await);
    assert_eq!(w.document.path(), Some(original.as_path()));
    assert!(w.document.snapshot().to_string().starts_with("UNSAVED_"));
    diff(&mut w, "2[f").await;
    assert_eq!(
        w.document.path(),
        Some(root.join("another/other.txt").as_path())
    );
    assert!(frame_with_cursor(&mut w, 140, 18).1.x > 34);
    assert_eq!(w.active_pane(), pane);
    diff(&mut w, "]f").await;
    assert!(w.document.path().is_none()); // Deleted file comparison, not a new working buffer.
    assert!(frame(&mut w, 140, 18).contains("deleted original"));
    diff(&mut w, "]f").await;
    assert_eq!(w.document.path(), Some(original.as_path()));
    assert!(w.document.snapshot().to_string().starts_with("UNSAVED_"));
    assert_eq!(w.tab_count(), 2);
    assert_eq!(fs::read_to_string(original).unwrap(), "other_original\n");

    diff(&mut w, ":gitdiffall --here --no-tree\n").await;
    assert!(!frame(&mut w, 100, 18).contains("Changes"));
    diff(&mut w, "[f").await;
    assert!(frame(&mut w, 100, 18).contains("deleted original"));
}

#[tokio::test]
async fn gitdiffrefresh_updates_visible_and_hidden_lists_without_touching_the_comparison() {
    for options in ["", " --no-tree"] {
        let (_dir, root) = fixture();
        let old = root.join("old-untracked.txt");
        fs::write(&old, "old untracked\n").unwrap();
        let other = root.join("src/other.txt");
        let path = root.join("src/price.txt");
        let mut w = Workspace::open(&other).unwrap();
        keys(&mut w, "iUNSAVED_OTHER_\x1b");
        open_file(&mut w, &path);
        keys(&mut w, "GiUNSAVED_PRICE_\x1b");
        diff(&mut w, &format!(":gitdiffall{options}\n")).await;
        if options.is_empty() {
            w.handle(Input::Control('l'));
        }
        keys(&mut w, "G");
        let (_, before_caret) = frame_with_cursor(&mut w, 139, 20);
        let state = (
            w.active_document_id(),
            w.view.cursor,
            w.view.top_line,
            w.view.left_column,
            w.document.revision(),
        );
        let disk = fs::read(&path).unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();
        fs::remove_file(old).unwrap();
        fs::remove_file(root.join("deleted.txt")).unwrap();
        let added = root.join("z-new.txt");
        fs::write(&added, "new external text\n").unwrap();

        let canceled = request(&mut w, ":gitdiffrefresh\n");
        assert!(w.diff_tree_loading());
        assert!(keys(&mut w, "dd:w\n").is_none());
        w.handle(Input::Escape);
        let canceled_reply = canceled.run().await;
        assert!(keys(&mut w, "]f").is_none());
        assert_eq!(w.message, "No next changed file");

        let fresh = request(&mut w, ":gitdiffrefresh\n");
        w.finish_git_diff(canceled_reply);
        assert!(w.diff_tree_loading());
        w.finish_git_diff(fresh.run().await);
        assert_eq!(w.message, "Changed files refreshed (4)");
        assert_eq!(
            (
                w.active_document_id(),
                w.view.cursor,
                w.view.top_line,
                w.view.left_column,
                w.document.revision()
            ),
            state
        );
        let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
        assert_eq!(caret, before_caret);
        assert_eq!(screen.contains("Changes"), options.is_empty());
        if options.is_empty() {
            for name in ["deleted.txt", "src/other.txt", "src/price.txt", "z-new.txt"] {
                assert!(screen.contains(name), "missing {name}");
            }
            assert!(!screen.contains("old-untracked.txt") && !screen.contains("staged-only.txt"));
        }
        diff(&mut w, "]f").await;
        assert_eq!(w.document.path(), Some(added.as_path()));
        diff(&mut w, "2[f").await;
        assert_eq!(w.document.path(), Some(other.as_path()));
        assert!(
            w.document
                .snapshot()
                .to_string()
                .starts_with("UNSAVED_OTHER_")
        );
        assert_eq!(fs::read(path).unwrap(), disk);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    }
}

#[tokio::test]
async fn gitdiffrefresh_keeps_a_comparison_that_is_no_longer_listed() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "externally staged after open\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiffall --no-tree\n").await;
    let document = w.active_document_id();
    git(&root, &["add", "src/price.txt"]);
    let added = root.join("z-new.txt");
    fs::write(&added, "new file\n").unwrap();
    diff(&mut w, ":gitdiffrefresh\n").await;
    assert_eq!(
        w.message,
        "List refreshed; current file is no longer listed"
    );
    assert_eq!(w.active_document_id(), document);
    assert_eq!(w.document.path(), Some(path.as_path()));
    diff(&mut w, "]f").await;
    assert_eq!(w.document.path(), Some(added.as_path()));
    assert!(keys(&mut w, "[f").is_none());
    assert_eq!(w.message, "No previous changed file");
}

#[tokio::test]
async fn gitdiffrefresh_preserves_sidebar_focus_and_reports_failure_without_replacing_the_view() {
    let (_dir, root) = fixture();
    let compared = root.join("src/price.txt");
    fs::write(&compared, "working edit\n").unwrap();
    fs::write(root.join("z-highlight.txt"), "highlight me\n").unwrap();
    let mut w = Workspace::open(&compared).unwrap();
    diff(&mut w, ":gitdiffall\n").await;
    frame(&mut w, 139, 20);
    w.handle(Input::Control('h'));
    keys(&mut w, "G");
    fs::write(root.join("a-new.txt"), "another file\n").unwrap();
    diff(&mut w, ":gitdiffrefresh\n").await;
    w.message.clear();
    let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
    assert!(caret.x < 34);
    assert!(
        screen
            .lines()
            .nth(caret.y as usize)
            .unwrap()
            .contains("z-highlight.txt")
    );
    assert_eq!(w.document.path(), Some(compared.as_path()));

    fs::rename(root.join(".git"), root.join("hidden-git-dir")).unwrap();
    diff(&mut w, ":gitdiffrefresh\n").await;
    assert!(w.message.starts_with("Cannot refresh changed files:"));
    assert_eq!(w.document.path(), Some(compared.as_path()));
    w.message.clear();
    assert_eq!(frame_with_cursor(&mut w, 139, 20), (screen, caret));
}

#[tokio::test]
async fn gitdiffrefresh_can_fill_an_empty_view_and_an_empty_sidebar_can_be_shown() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiffall --no-tree\n").await;
    assert!(frame(&mut w, 139, 20).contains("No unstaged changes"));
    diff(&mut w, " e").await;
    let (screen, _) = frame_with_cursor(&mut w, 139, 20);
    assert!(screen.contains("Changes") && screen.contains("No unstaged changes"));
    diff(&mut w, ":gitdiffall --here --no-tree\n").await;
    let added = root.join("new.txt");
    fs::write(&added, "added after opening\n").unwrap();
    diff(&mut w, ":gitdiffrefresh\n").await;
    assert!(frame(&mut w, 139, 20).contains("No file selected"));
    diff(&mut w, "]f").await;
    assert_eq!(w.document.path(), Some(added.as_path()));
}

#[tokio::test]
async fn switch_between_changes_and_explorer_without_moving_either_caret() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "saved change\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let editor = w.active_pane();
    diff(&mut w, ":gitdiffall --no-tree\n").await;
    let comparison = w.active_pane();
    frame(&mut w, 180, 20);
    assert!(keys(&mut w, ":vsplit\n").is_none());
    let split = w.active_pane();
    assert_ne!(split, comparison);
    assert_eq!(w.pane_count(), 2);
    let Some(Effect::Explorer(open)) = keys(&mut w, " e") else {
        panic!("ordinary editor splits still open Explorer");
    };
    w.finish_explorer(open.run().await);
    let explorer = w.active_pane();
    assert_ne!(explorer, split);
    keys(&mut w, "G");
    let row = w.cursor_line();
    assert!(row > 0);
    assert!(frame(&mut w, 180, 20).contains("Space e Changes"));

    let pending = request(&mut w, " e");
    assert_eq!(w.active_pane(), comparison);
    w.handle(Input::Escape);
    w.finish_git_diff(pending.run().await);
    assert!(!frame(&mut w, 180, 20).contains("Changes"));
    diff(&mut w, " e").await;
    assert!(frame(&mut w, 180, 20).contains("Changes"));
    assert_eq!(w.pane_count(), 3);
    assert!(frame(&mut w, 180, 20).contains("Space E Explorer"));
    let left = frame_with_cursor(&mut w, 180, 20).1;
    assert!(keys(&mut w, " E").is_none());
    assert_eq!(w.active_pane(), explorer);
    assert_eq!(w.cursor_line(), row);
    assert!(keys(&mut w, " e").is_none());
    assert_eq!(w.active_pane(), comparison);
    assert_eq!(frame_with_cursor(&mut w, 180, 20).1, left);
    w.handle(Input::Control('l'));
    assert!(frame_with_cursor(&mut w, 180, 20).1.x > left.x);
    assert!(keys(&mut w, " e").is_none());
    assert_eq!(frame_with_cursor(&mut w, 180, 20).1, left);

    keys(&mut w, "gT");
    assert_eq!(w.active_pane(), editor);
    let Some(Effect::Explorer(open)) = keys(&mut w, " e") else {
        panic!("expected the project explorer in the ordinary tab");
    };
    w.finish_explorer(open.run().await);
    assert_eq!(w.pane_count(), 2);
}

#[tokio::test]
async fn explorer_beside_changes_opens_files_without_replacing_the_comparison() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "changed\n").unwrap();
    fs::write(root.join("other.txt"), "another\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiffall\n").await;
    let comparison = w.active_pane();
    frame(&mut w, 180, 20);
    keys(&mut w, " egg");
    let Some(Effect::Explorer(open)) = keys(&mut w, " E") else {
        panic!("expected Explorer beside Changes");
    };
    w.finish_explorer(open.run().await);
    let explorer = w.active_pane();
    let Some(Effect::Open(open)) = keys(&mut w, "G\n") else {
        panic!("expected a file open");
    };
    w.finish_open(open.read(None));
    assert_ne!(w.active_pane(), comparison);
    assert_eq!(w.pane_count(), 3);
    assert!(keys(&mut w, " e").is_none());
    assert_eq!(w.active_pane(), explorer);
    assert!(keys(&mut w, " e").is_none());
    assert_eq!(w.active_pane(), comparison);
    assert_eq!(w.document.path(), Some(path.as_path()));
    let (screen, caret) = frame_with_cursor(&mut w, 180, 20);
    assert!(
        screen
            .lines()
            .nth(caret.y as usize)
            .unwrap()
            .contains("other.txt")
    );
}

#[tokio::test]
async fn changes_tree_motions_search_and_yank_leave_the_working_buffer_alone() {
    let (_dir, root) = fixture();
    for filename in ["needle-a.txt", "needle-b.txt", "Third[1].txt", "Third1.txt"] {
        fs::write(root.join(filename), "comparison text\n").unwrap();
    }
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "Gi needle-in-right\x1b");
    diff(&mut w, ":gitdiffall\n").await;
    let pane = w.active_pane();
    w.handle(Input::Control('l'));
    keys(&mut w, "G");
    let (_, right) = frame_with_cursor(&mut w, 140, 17);
    let before = (w.view.cursor, w.view.top_line, w.document.revision());
    assert!(right.x > 34);
    assert!(keys(&mut w, " e").is_none());
    assert_eq!(w.active_pane(), pane);
    let (screen, left) = frame_with_cursor(&mut w, 140, 17);
    assert!(
        left.x < 34
            && screen
                .lines()
                .nth(left.y as usize)
                .unwrap()
                .chars()
                .take(24)
                .collect::<String>()
                .contains("price.txt")
    );

    assert!(
        keys(&mut w, "/needle").is_none(),
        "no document-search effect"
    );
    let prompt = w.prompt().expect("ordinary search prompt");
    assert_eq!((prompt.text, prompt.mode), ("needle", Mode::Insert));
    let screen = frame(&mut w, 140, 17);
    assert!(
        screen.contains("Exact") && screen.contains("1/2"),
        "{screen}"
    );
    w.handle(Input::Control('c'));
    assert!(w.prompt().is_none());
    assert_eq!(frame_with_cursor(&mut w, 140, 17).1, left);
    assert!(
        keys(&mut w, "/needle\n").is_none(),
        "Enter must not submit a document search"
    );
    let check_row = |w: &mut Workspace, name: &str| {
        let (screen, cursor) = frame_with_cursor(w, 140, 17);
        assert!(cursor.x < 34);
        assert!(
            screen
                .lines()
                .nth(cursor.y as usize)
                .unwrap()
                .contains(name)
        );
    };
    check_row(&mut w, "needle-a.txt");
    let matched = frame_with_cursor(&mut w, 140, 17).1;
    keys(&mut w, "l");
    let right = frame_with_cursor(&mut w, 140, 17).1;
    assert_eq!(right, Position::new(matched.x + 1, matched.y));
    keys(&mut w, "h");
    assert_eq!(frame_with_cursor(&mut w, 140, 17).1, matched);
    keys(&mut w, "w");
    let word = frame_with_cursor(&mut w, 140, 17).1;
    assert_eq!(word.y, matched.y);
    assert!(
        word.x > right.x,
        "w should advance by more than one character"
    );
    keys(&mut w, "b");
    assert!(keys(&mut w, "v2ly").is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "nee");
    keys(&mut w, "n");
    check_row(&mut w, "needle-b.txt");
    keys(&mut w, "N");
    check_row(&mut w, "needle-a.txt");
    assert!(keys(&mut w, "?needle\n").is_none());
    check_row(&mut w, "needle-b.txt");
    assert_eq!(w.document.path(), Some(path.as_path()));
    assert_eq!(
        (w.view.cursor, w.view.top_line, w.document.revision()),
        before
    );
    assert!(w.view.search_highlights(w.document.revision()).is_empty());

    // A hidden tree keeps the caret at the search origin. Widening resumes
    // the literal preview; it must not replay Enter sent while hidden.
    let hidden = frame(&mut w, 23, 17);
    assert!(hidden.lines().last().unwrap().ends_with("4:1"), "{hidden}");
    assert!(keys(&mut w, "/Third[1]").is_none());
    w.handle(Input::Control('t'));
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.prompt().unwrap().text, "Third[1]");
    let hidden_search = frame(&mut w, 23, 17);
    assert!(
        hidden_search.lines().last().unwrap().ends_with("4:1"),
        "{hidden_search}"
    );
    let widened = frame(&mut w, 140, 17);
    assert!(
        widened.contains("Exact") && widened.contains("1/1"),
        "{widened}"
    );
    assert!(
        widened.lines().last().unwrap().ends_with("2:1"),
        "{widened}"
    );
    assert_eq!(w.prompt().unwrap().text, "Third[1]");
    let hidden_again = frame(&mut w, 23, 17);
    assert!(
        hidden_again.lines().last().unwrap().ends_with("4:1"),
        "{hidden_again}"
    );
    w.handle(Input::Control('c'));
    assert!(w.prompt().is_none());
    check_row(&mut w, "needle-b.txt");
    frame(&mut w, 23, 17);
    assert!(keys(&mut w, "jjGGdd:w\n").is_none());
    assert_eq!(w.document.revision(), before.2);
    check_row(&mut w, "needle-b.txt");
    let opening = request(&mut w, "\n");
    assert!(w.diff_tree_loading());
    w.handle(Input::Control('l'));
    assert!(keys(&mut w, "ggdd:w\n").is_none());
    assert_eq!(w.document.revision(), before.2);
    w.finish_git_diff(opening.run().await);
    assert_eq!(w.document.path(), Some(root.join("needle-b.txt").as_path()));
}

#[tokio::test]
async fn space_e_shows_the_changed_file_tree_in_a_diff_opened_without_it() {
    let (_dir, root) = fixture();
    fs::write(root.join("only-new.txt"), "untracked\n").unwrap();
    let mut w = Workspace::open(&root.join("src/price.txt")).unwrap();
    keys(&mut w, "i!\x1b");
    diff(&mut w, ":gitdiff --here --no-tree\n").await;
    let pane = w.active_pane();
    let id = w.active_document_id();
    frame(&mut w, 120, 18);
    let before = w.document.revision();
    let canceled = request(&mut w, " e");
    assert!(keys(&mut w, "/price\ndd:w\n").is_none());
    assert!(w.prompt().is_none());
    w.handle(Input::Escape);
    w.finish_git_diff(canceled.run().await);
    assert!(!frame(&mut w, 120, 18).contains("Changes"));
    assert_eq!(w.document.revision(), before);
    diff(&mut w, " e").await;
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.active_document_id(), id);
    let (screen, cursor) = frame_with_cursor(&mut w, 120, 18);
    assert!(screen.contains("Changes") && screen.contains("only-new.txt"));
    assert!(cursor.x < 34);
}

#[tokio::test]
async fn here_keeps_neighbor_and_restores_exact_view_and_explicit_columns() {
    let (_dir, root) = fixture();
    let mut w = Workspace::open(&root.join("src/price.txt")).unwrap();
    keys(&mut w, ":vs\n");
    let pane = w.active_pane();
    let source = w.active_document_id();
    keys(&mut w, "G0cwunsaved_fee\x1b0");
    frame(&mut w, 140, 20);
    let layout = w.layout_panes(140, 18);
    let (_, view) = w.pane_content(pane).unwrap();
    let saved = (view.cursor, view.top_line, view.left_column);
    diff(&mut w, ":gitdiff --here --tree --side-by-side\n").await;
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.tab_count(), 1);
    assert_eq!(w.layout_panes(140, 18), layout);
    let fixed = frame(&mut w, 140, 20);
    assert!(
        fixed.contains("Changes") && fixed.contains("Index ·") && fixed.contains("Live buffer ·")
    );
    let narrow = frame(&mut w, 120, 20);
    assert!(narrow.contains("Index ·") && narrow.contains("Live buffer ·"));
    assert!(!narrow.contains("Index →"));
    keys(&mut w, ":q\n");
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.layout_panes(140, 18), layout);
    let (_, view) = w.pane_content(pane).unwrap();
    assert_eq!((view.cursor, view.top_line, view.left_column), saved);
}

#[tokio::test]
async fn comparison_hunk_reader_reaches_a_large_deletion_and_restores_the_live_view() {
    let (_dir, root) = fixture();
    let path = root.join("deletion.txt");
    let removed: String = (1..=1000)
        .map(|row| format!("removed_{row:04}\n"))
        .collect();
    let before = format!("first original\na\nb\nc\nanchor\n{removed}last survivor\nend\n");
    let working = "first changed\na\nb\nc\nanchor\nlast survivor\nend\n";
    fs::write(&path, &before).unwrap();
    git(&root, &["add", "deletion.txt"]);
    fs::write(&path, working).unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiffall --here\n").await;
    w.handle(Input::Control('l'));
    keys(&mut w, "]c");
    for (width, height) in [(80, 16), (155, 21)] {
        let (_, live_caret) = frame_with_cursor(&mut w, width, height);
        let live_state = (w.view.cursor, w.view.top_line, w.document.revision());
        keys(&mut w, "g/");
        let (screen, caret) = frame_with_cursor(&mut w, width, height);
        assert_eq!(caret, live_caret);
        assert!(screen.contains("Hunk 2/2 · read-only"));
        assert!(screen.contains("removed_0001"));
        keys(&mut w, "g/");
        let removed_at_caret = |w: &mut Workspace, width, height| -> usize {
            let (screen, caret) = frame_with_cursor(w, width, height);
            assert!(screen.contains("Changes"));
            let row = screen.lines().nth(caret.y as usize).unwrap();
            row.split_whitespace()
                .find_map(|part| part.strip_prefix("removed_"))
                .unwrap_or_else(|| panic!("expected a removed row at the reader caret: {row}"))
                .parse()
                .unwrap()
        };
        for _ in 0..82 {
            w.handle(Input::Control('d'));
        }
        // Get well beyond the inline deletion while remaining in the reader.
        let deep = removed_at_caret(&mut w, width, height);
        assert!(
            (500..900).contains(&deep),
            "reader reached removed row {deep}"
        );
        w.handle(Input::Control('d'));
        // The status and reader headings are not text rows.
        assert_eq!(
            removed_at_caret(&mut w, width, height),
            deep + usize::from((height - 2) / 2)
        );
        w.handle(Input::Control('u'));
        assert_eq!(removed_at_caret(&mut w, width, height), deep);
        assert_eq!(removed_at_caret(&mut w, 67, 14), deep);
        keys(&mut w, "G");
        assert!(frame(&mut w, width, height).contains("removed_1000"));
        keys(&mut w, "gg");
        assert!(frame(&mut w, width, height).contains("removed_0001"));
        // Edit and save keys are owned by the focused read-only reader.
        assert!(keys(&mut w, "dd:w\n\x1b").is_none());
        let (screen, caret) = frame_with_cursor(&mut w, width, height);
        assert!(!screen.contains("read-only"));
        assert_eq!(caret, live_caret);
        assert_eq!(
            (w.view.cursor, w.view.top_line, w.document.revision()),
            live_state
        );
    }
    assert_eq!(fs::read_to_string(path).unwrap(), working);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn comparison_hunk_reader_handles_eof_and_refuses_a_stale_hunk() {
    let (_dir, root) = fixture();
    let path = root.join("tail.txt");
    fs::write(&path, "survivor\nend-of-index").unwrap();
    git(&root, &["add", "tail.txt"]);
    fs::write(&path, "survivor\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiff --here\n").await;
    keys(&mut w, "g/g/G");
    let screen = frame(&mut w, 90, 18);
    assert!(screen.contains("end-of-index [no newline]"), "{screen}");
    keys(&mut w, "\x1bggi!\x1bg/");
    assert_eq!(w.message, "Git comparison is updating; try again");
    let request = w.next_git_diff_update().expect("live diff refresh");
    w.finish_git_diff(request.run().await);
    keys(&mut w, "g/g/");
    let screen = frame(&mut w, 90, 18);
    assert!(screen.contains("Hunk 1/1 · read-only") && screen.contains("!survivor"));
}

#[tokio::test]
async fn comparison_hunk_reader_keeps_input_after_an_external_reload_and_stale_reply() {
    let (_dir, root) = fixture();
    let path = root.join("reload.txt");
    fs::write(&path, "survivor\nold deleted row\nlast\n").unwrap();
    git(&root, &["add", "reload.txt"]);
    fs::write(&path, "survivor\nlast\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiff --here\n").await;
    keys(&mut w, "g/g/");
    assert!(frame(&mut w, 90, 18).contains("Hunk 1/1 · read-only ·"));
    let reload = |w: &mut Workspace, text| {
        fs::write(&path, text).unwrap();
        let result = w.prepare_file_check().unwrap().read();
        w.finish_file_check(result);
        assert!(w.message.contains("Reloaded"));
    };
    reload(&mut w, "first external revision\nlast\n");
    let delayed = w.next_git_diff_update().unwrap();
    let live = "latest external revision\nlast\n";
    reload(&mut w, live);
    let revision = w.document.revision();
    w.finish_git_diff(delayed.run().await);
    let current = w.next_git_diff_update().unwrap();
    w.finish_git_diff(current.run().await);
    let screen = frame(&mut w, 90, 18);
    assert!(screen.contains("read-only snapshot") && screen.contains("old deleted row"));
    assert!(keys(&mut w, "dd:w\n").is_none());
    assert_eq!(w.document.snapshot().to_string(), live);
    assert_eq!(w.document.revision(), revision);
    assert!(!w.document.is_dirty());
    keys(&mut w, "q");
    let screen = frame(&mut w, 90, 18);
    assert!(!screen.contains("read-only") && screen.contains("latest external revision"));
    assert_eq!(fs::read_to_string(path).unwrap(), live);
}

#[tokio::test]
async fn comparison_hunk_reader_restores_the_working_scroll_after_a_resize_round_trip() {
    let (_dir, root) = fixture();
    let path = root.join("resize.txt");
    let survivor = "start-of-survivor ".to_owned() + &"x".repeat(105) + "Z\n";
    fs::write(&path, format!("head\nremoved\n{survivor}")).unwrap();
    git(&root, &["add", "resize.txt"]);
    fs::write(&path, format!("head\n{survivor}")).unwrap();
    for columns in ["unified", "side-by-side"] {
        let mut w = Workspace::open(&path).unwrap();
        diff(&mut w, &format!(":gitdiff --here --{columns}\n")).await;
        frame(&mut w, 155, 25);
        keys(&mut w, "$");
        let (original, working_caret) = frame_with_cursor(&mut w, 155, 25);
        let viewport = (w.view.top_line, w.view.left_column, w.view.cursor);
        keys(&mut w, "g/g/");
        assert!(frame(&mut w, 80, 16).contains("read-only"));
        assert!(w.view.left_column > viewport.1);
        assert!(frame(&mut w, 155, 25).contains("read-only"));
        keys(&mut w, "\x1b");
        let (restored, caret) = frame_with_cursor(&mut w, 155, 25);
        assert_eq!(
            (w.view.top_line, w.view.left_column, w.view.cursor),
            viewport
        );
        assert_eq!((restored, caret), (original, working_caret));
    }
}

#[tokio::test]
async fn comparison_hunk_reader_can_pan_beyond_the_inline_line_limit() {
    let (_dir, root) = fixture();
    let path = root.join("wide.txt");
    fs::write(&path, format!("{}long-row-tail界\n", "x".repeat(5000))).unwrap();
    git(&root, &["add", "wide.txt"]);
    fs::write(&path, "replacement\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiff --here\n").await;
    keys(&mut w, "g/g/$");
    let (screen, caret) = frame_with_cursor(&mut w, 80, 18);
    assert!(screen.contains("long-row-tail界"), "{screen}");
    assert!(caret.x < 79);
    keys(&mut w, "h");
    let (_, left) = frame_with_cursor(&mut w, 80, 18);
    assert_eq!(left.x + 1, caret.x);
    keys(&mut w, "0");
    assert!(!frame(&mut w, 80, 18).contains("long-row-tail"));
}

async fn project_stage(w: &mut Workspace, command: &str) {
    let Some(Effect::GitStage(stage)) = keys(w, command) else {
        panic!("expected stage request: {}", w.message)
    };
    w.finish_git_stage(stage.run().await);
}

#[tokio::test]
async fn project_stage_reviews_a_narrow_scope_and_refuses_a_changed_target_set() {
    let (_dir, root) = fixture();
    let mut w = Workspace::open(&root.join("src/price.txt")).unwrap();
    keys(
        &mut w,
        &format!(":project {}\n", root.join("src").display()),
    );
    fs::write(root.join("src/new.txt"), "new\n").unwrap();
    fs::write(root.join("outside[*].txt"), "outside\n").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    project_stage(&mut w, " ga").await;
    let screen = frame(&mut w, 122, 28);
    assert!(
        screen.contains("Stage saved") && screen.contains("Esc Cancel"),
        "{screen}"
    );
    assert!(
        screen.contains("[outside] Added \"outside[*].txt\""),
        "{screen}"
    );
    assert!(screen.contains("src/new.txt") && screen.contains("Entire checkout"));
    assert!(!screen.contains("staged-only.txt"));
    keys(&mut w, "\n\x1b");
    assert!(!w.reviewing_git_stage());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    project_stage(&mut w, " ga").await;
    assert!(keys(&mut w, "s").is_none()); // The replacement has not been painted.
    assert!(frame(&mut w, 122, 28).contains("s Stage saved"));
    fs::write(root.join("late.txt"), "must not be staged\n").unwrap();
    project_stage(&mut w, "s").await;
    assert!(w.message.contains("paths changed"), "{}", w.message);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[tokio::test]
async fn a_foreign_pin_requires_review_and_cannot_stage_without_room_to_show_it() {
    let (_a, a) = fixture();
    let (_b, b) = fixture();
    fs::write(a.join("outside.txt"), "not the target\n").unwrap();
    fs::write(b.join("outside.txt"), "pinned target\n").unwrap();
    let original_a = fs::read(a.join(".git/index")).unwrap();
    let original_b = fs::read(b.join(".git/index")).unwrap();
    let mut w = Workspace::open(&a.join("src/price.txt")).unwrap();
    keys(&mut w, &format!(":project {}\n", b.display()));
    w.message.clear();
    let screen = frame(&mut w, 43, 14);
    assert!(screen.lines().last().unwrap().contains("[pin"), "{screen}");

    project_stage(&mut w, " ga").await;
    assert!(w.reviewing_git_stage());
    let screen = frame(&mut w, 17, 4);
    assert!(screen.contains("Resize"), "{screen}");
    assert!(keys(&mut w, "s").is_none());
    assert!(w.reviewing_git_stage());
    assert_eq!(fs::read(b.join(".git/index")).unwrap(), original_b);

    let screen = frame(&mut w, 96, 20);
    assert!(
        screen.contains("not the focused file's checkout"),
        "{screen}"
    );
    assert!(
        screen.contains(&b.to_string_lossy().to_string()),
        "{screen}"
    );
    project_stage(&mut w, "s").await;
    assert_ne!(fs::read(b.join(".git/index")).unwrap(), original_b);
    assert_eq!(fs::read(a.join(".git/index")).unwrap(), original_a);
}

#[tokio::test]
async fn a_staged_comparison_can_clear_a_pin_without_closing_the_review() {
    let (_dir, root) = fixture();
    let mut w = Workspace::open(&root.join("src/price.txt")).unwrap();
    keys(&mut w, &format!(":project {}\n", root.display()));
    diff(&mut w, ":gitdiffall --staged\n").await;
    w.handle(Input::Control('h'));
    w.message.clear();
    let screen = frame(&mut w, 43, 14);
    assert!(screen.lines().last().unwrap().contains("[pin"), "{screen}");
    keys(&mut w, ":project!\n");
    assert!(
        w.message.contains("Project root: automatic"),
        "{}",
        w.message
    );
    let screen = frame(&mut w, 43, 14);
    assert!(
        screen.contains("Staged changes") && !screen.contains("[pin"),
        "{screen}"
    );
}

fn complete_picker(w: &mut Workspace, mut effect: Option<Effect>) {
    while let Some(Effect::Picker(request)) = effect {
        effect = w.finish_picker(request.run());
    }
    assert!(
        effect.is_none(),
        "unexpected effect while filtering buffers"
    );
}

fn filter_buffer_picker(w: &mut Workspace, query: &str) {
    let effect = w.handle(Input::Paste(query.into()));
    complete_picker(w, effect);
    assert_eq!(w.picker().unwrap().len(), 1);
}

fn filter_open_buffers(w: &mut Workspace, query: &str) {
    let effect = keys(w, ":buffers\n");
    complete_picker(w, effect);
    filter_buffer_picker(w, query);
}

#[tokio::test]
async fn buffer_picker_refuses_to_split_a_staged_comparison() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(139, 20);
    diff(&mut w, ":gitdiffall --staged\n").await;
    let owner = w.active_pane();
    filter_open_buffers(&mut w, "Git diff");
    for input in [Input::Control('v'), Input::Control('s')] {
        assert!(w.handle(input).is_none());
        assert_eq!(
            w.active_pane(),
            owner,
            "must not open a bare snapshot split"
        );
        assert_eq!(w.pane_count(), 1);
        assert!(w.message.contains("Cannot split a Git comparison"));
        assert!(w.picker().is_some());
    }
    w.handle(Input::Control('c'));
    for command in [":vsplit\n", ":split\n", ":w\n", ":wq\n"] {
        assert!(keys(&mut w, command).is_none());
        assert_eq!(w.message, "Comparison is read-only");
        assert_eq!(w.pane_count(), 1);
        assert!(w.prompt().is_none() && !w.should_quit);
    }
}

#[tokio::test]
async fn buffer_picker_previews_and_focuses_a_parked_staged_review() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "disk_working_marker\na\nb\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "ccunsaved_working_marker\x1b");
    let source = w.active_pane();
    let source_caret = (w.cursor_line(), w.cursor_column());
    diff(&mut w, ":gitdiffall --staged\n").await;
    let owner = w.active_pane();
    frame(&mut w, 139, 20);
    keys(&mut w, "jjl");

    let mut terminal = Terminal::new(TestBackend::new(139, 20)).unwrap();
    let mut preview = |w: &mut Workspace, caret_text: &str| {
        let selection = w.picker().unwrap().selection();
        let reply = w.next_picker_preview().unwrap().run();
        w.finish_picker_preview(reply);
        assert_eq!(w.picker().unwrap().selection(), selection);
        assert!(w.next_picker_preview().is_none());
        assert_eq!(w.active_pane(), source);
        assert_eq!((w.cursor_line(), w.cursor_column()), source_caret);
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        let screen = terminal.backend().buffer();
        let rows: Vec<_> = (1..18)
            .map(|y| {
                let text: String = (70..129).map(|x| screen[(x, y)].symbol()).collect();
                // The preview highlights the caret's line, not just the first row.
                if text.contains(caret_text) {
                    assert_eq!(
                        screen[(70, y)].bg,
                        den::theme::Theme::default().picker_preview_line.into()
                    );
                }
                text
            })
            .collect();
        let text = rows.join("\n");
        assert!(text.contains(caret_text), "{text}");
        text
    };

    for (focus_tree, input) in [(false, Input::Enter), (true, Input::Control('o'))] {
        if focus_tree {
            w.handle(Input::Control('h'));
            keys(&mut w, "Gl");
        }
        let (_, parked_caret) = frame_with_cursor(&mut w, 139, 20);
        keys(&mut w, "gT");
        filter_open_buffers(&mut w, "Git diff");
        let text = preview(
            &mut w,
            if focus_tree {
                "staged-only.txt"
            } else {
                "staged_price"
            },
        );
        assert_eq!(text.contains("original_price"), !focus_tree);
        assert!(!text.contains("working_marker"), "{text}");
        assert!(frame(&mut w, 139, 20).contains("Buffers · Enter open · Ctrl-o focus"));

        // Change the query after previewing; the picker still owns input.
        w.handle(Input::Control('u'));
        filter_buffer_picker(&mut w, "price.txt");
        let text = preview(&mut w, "unsaved_working_marker");
        assert!(!text.contains("disk_working_marker") && !text.contains("staged_price"));
        w.handle(Input::Control('u'));
        filter_buffer_picker(&mut w, "Git diff");
        assert!(w.handle(input).is_none());
        assert_eq!(w.active_pane(), owner);
        assert!(w.picker().is_none());
        assert_eq!(frame_with_cursor(&mut w, 139, 20).1, parked_caret);
    }
}

#[tokio::test]
async fn buffer_picker_reports_an_empty_staged_review() {
    let (_dir, root) = fixture();
    git(&root, &["reset", "-q", "HEAD", "--", "."]);
    let mut w = Workspace::open(&root.join("src/price.txt")).unwrap();
    diff(&mut w, ":gitdiffall --staged\n").await;
    keys(&mut w, "gT");
    filter_open_buffers(&mut w, "Git diff");
    let reply = w.next_picker_preview().unwrap().run();
    w.finish_picker_preview(reply);
    assert!(frame(&mut w, 139, 20).contains("No text to preview"));
}

#[tokio::test]
async fn buffer_picker_selects_the_staged_comparisons_own_window() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_pane();
    diff(&mut w, ":gitdiffall --staged\n").await;
    let owner = w.active_pane();
    let (_, cursor) = frame_with_cursor(&mut w, 139, 20);
    keys(&mut w, "l");
    let (_, moved) = frame_with_cursor(&mut w, 139, 20);
    assert_ne!(cursor, moved);

    for input in [Input::Enter, Input::Control('o')] {
        keys(&mut w, "gT");
        assert_eq!(w.active_pane(), source);
        filter_open_buffers(&mut w, "Git diff");
        assert!(w.handle(input).is_none());
        assert_eq!(w.active_pane(), owner);
        assert!(w.picker().is_none());
        let (screen, cursor) = frame_with_cursor(&mut w, 139, 20);
        assert_eq!(cursor, moved);
        assert!(screen.contains("HEAD → Index (read-only)") && screen.contains("staged_price"));
    }
}

#[tokio::test]
async fn buffer_picker_refuses_a_batch_with_a_marked_comparison_even_when_filtered_out() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_pane();
    diff(&mut w, ":gitdiffall --staged\n").await;
    keys(&mut w, "gT");
    filter_open_buffers(&mut w, "price.txt");
    w.handle(Input::Tab);
    let effect = w.handle(Input::Control('u'));
    complete_picker(&mut w, effect);
    filter_buffer_picker(&mut w, "Git diff");
    w.handle(Input::Tab);
    let effect = w.handle(Input::Control('u'));
    complete_picker(&mut w, effect);
    filter_buffer_picker(&mut w, "price.txt");
    for input in [Input::Enter, Input::Control('v')] {
        assert!(
            w.handle(input).is_none(),
            "batch must be refused before loading"
        );
        assert_eq!(w.active_pane(), source);
        assert_eq!(w.pane_count(), 1);
        assert_eq!(w.document.path(), Some(path.as_path()));
        assert!(w.message.contains("Cannot batch-open a Git comparison"));
        assert!(w.picker().is_some());
    }
}

#[tokio::test]
async fn buffer_picker_still_splits_and_writes_the_live_comparison_file() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(139, 20);
    let document = w.active_document_id();
    keys(&mut w, "iworking_\x1b");
    diff(&mut w, ":gitdiff --here\n").await;
    let comparison = w.active_pane();
    filter_open_buffers(&mut w, "price.txt");
    assert!(w.handle(Input::Control('v')).is_none());
    assert_eq!(w.active_document_id(), document);
    assert_ne!(w.active_pane(), comparison);
    assert_eq!(w.pane_count(), 2);
    keys(&mut w, "gg0iSAVED_\x1b");
    let Some(Effect::Save {
        request,
        quit_after,
    }) = keys(&mut w, ":wq\n")
    else {
        panic!(
            "expected a backing-file write from the split: {}",
            w.message
        );
    };
    assert!(quit_after);
    w.finish_pane_save(document, w.active_pane(), request.write(), quit_after);
    assert_eq!(w.active_pane(), comparison);
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.active_document_id(), document);
    assert!(!w.document.is_dirty());
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .starts_with("SAVED_working_staged_price\n")
    );
}

#[tokio::test]
async fn closing_a_buffer_beside_a_snapshot_does_not_reuse_the_comparison_as_fallback() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    let file = w.active_document_id();
    w.layout_panes(139, 20);
    diff(&mut w, ":gitdiffall --staged\n").await;
    let owner = w.active_pane();
    let comparison = w.active_document_id();
    let Some(Effect::Open(request)) = keys(&mut w, &format!(":vsplit {}\n", path.display())) else {
        panic!("expected a split with the working file: {}", w.message);
    };
    w.finish_open(request.read(None));
    let editor = w.active_pane();
    w.handle(Input::Control('6'));
    assert_eq!(w.active_pane(), editor);
    assert_eq!(w.active_document_id(), file);
    keys(&mut w, ":bd\n");
    assert_eq!(w.active_pane(), editor);
    assert_ne!(w.active_document_id(), comparison);
    assert!(w.document.path().is_none() && w.document.is_empty());
    filter_open_buffers(&mut w, "Git diff");
    w.handle(Input::Enter);
    assert_eq!(w.active_pane(), owner);
    assert_eq!(w.active_document_id(), comparison);
}

#[tokio::test]
async fn closing_the_comparison_does_not_make_its_placeholder_reopenable() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(139, 20);
    diff(&mut w, ":gitdiffall --staged\n").await;
    let owner = w.active_pane();
    let Some(Effect::Open(request)) = keys(&mut w, &format!(":vsplit {}\n", path.display())) else {
        panic!("expected a split with the working file: {}", w.message);
    };
    w.finish_open(request.read(None));
    let working = w.active_pane();
    assert_ne!(working, owner);
    keys(&mut w, ":bn\n");
    assert_eq!(w.active_pane(), working);
    assert_eq!(w.document.path(), Some(path.as_path()));

    w.handle(Input::Control('w'));
    keys(&mut w, "p");
    assert_eq!(w.active_pane(), owner);
    keys(&mut w, ":close\n");
    assert_eq!(w.active_pane(), working);
    assert_eq!(w.pane_count(), 1);
    let effect = keys(&mut w, ":buffers\n");
    complete_picker(&mut w, effect);
    assert_eq!(
        w.picker().unwrap().len(),
        1,
        "only the working file remains"
    );
    let effect = w.handle(Input::Paste("Git diff".into()));
    complete_picker(&mut w, effect);
    assert!(w.picker().unwrap().is_empty());
    w.handle(Input::Control('c'));
    w.handle(Input::Control('6'));
    assert_eq!(w.message, "No alternate buffer");
    keys(&mut w, ":bd\n");
    keys(&mut w, "inew scratch\x1b");
    assert_eq!(w.document.snapshot().to_string(), "new scratch");
    assert!(keys(&mut w, ":w\n").is_none());
    assert_eq!(w.prompt().unwrap().text, "w ");
}

#[tokio::test]
async fn removing_the_comparison_beside_explorer_keeps_other_tabs_and_rejects_stale_rows() {
    use den::editing::{Command as EditCommand, panes::PaneCommand};

    for command in [":close\n", ":only\n", "stale picker"] {
        let (_dir, root) = fixture();
        let path = root.join("src/price.txt");
        let disk = fs::read_to_string(&path).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        let source = w.active_pane();
        let file = w.active_document_id();
        keys(&mut w, "iunsaved_\x1b");
        frame(&mut w, 139, 20);
        diff(&mut w, ":gitdiffall --staged\n").await;
        let owner = w.active_pane();
        let Some(Effect::Explorer(open)) = keys(&mut w, " E") else {
            panic!(
                "expected Explorer beside the staged comparison: {}",
                w.message
            );
        };
        w.finish_explorer(open.run().await);
        let explorer = w.active_pane();
        let explorer_item = w.active_document_id();
        assert_ne!(explorer, owner);
        assert_eq!(w.pane_count(), 2);

        if command == "stale picker" {
            filter_open_buffers(&mut w, "Git diff");
            // Remove the owner while a picker still has its old candidate list.
            assert!(w.execute(EditCommand::Pane(PaneCommand::Only)).is_none());
            let reply = w.next_picker_preview().unwrap().run();
            w.finish_picker_preview(reply);
            assert!(frame(&mut w, 139, 20).contains("Buffer preview unavailable"));
            for input in [Input::Enter, Input::Control('o'), Input::Control('v')] {
                assert!(w.handle(input).is_none());
                assert_eq!(w.message, "This buffer is no longer open");
                assert!(w.picker().is_some());
            }
            w.handle(Input::Control('c'));
        } else {
            if command == ":close\n" {
                w.handle(Input::Control('l'));
                assert_eq!(w.active_pane(), owner);
            }
            keys(&mut w, command);
        }
        assert_eq!(w.active_pane(), explorer);
        assert_eq!(w.active_document_id(), explorer_item);
        assert_eq!(w.pane_count(), 1);
        assert_eq!(w.tab_count(), 2);
        w.handle(Input::Control('6'));
        assert_eq!(w.message, "No alternate buffer");
        let effect = keys(&mut w, ":buffers\n");
        complete_picker(&mut w, effect);
        assert_eq!(
            w.picker().unwrap().len(),
            2,
            "only Explorer and the source file remain"
        );
        w.handle(Input::Control('c'));
        keys(&mut w, "gT");
        assert_eq!(w.active_pane(), source);
        assert_eq!(w.active_document_id(), file);
        assert_eq!(w.document.snapshot().to_string(), format!("unsaved_{disk}"));
        assert_eq!(fs::read_to_string(path).unwrap(), disk);
    }
}

#[tokio::test]
async fn reopening_a_staged_comparison_in_place_restores_the_original_file() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let mut w = Workspace::open(&path).unwrap();
    let document = w.active_document_id();
    keys(&mut w, "j");
    for _ in 0..2 {
        diff(&mut w, ":gitdiffall --here --staged\n").await;
        assert_ne!(w.active_document_id(), document);
    }
    keys(&mut w, ":close\n");
    assert_eq!(w.active_document_id(), document);
    assert_eq!(w.cursor_line(), 1);
}

#[tokio::test]
async fn staged_diff_uses_head_and_index_even_with_dirty_live_text_and_refreshes_in_place() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "disk_only\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "iunsaved_only\x1b");
    let source = w.active_document_id();
    diff(&mut w, ":gitdiffall --staged --unified\n").await;
    let screen = frame(&mut w, 139, 20);
    assert!(
        screen.contains("HEAD → Index (read-only)") && screen.contains("Staged changes"),
        "{screen}"
    );
    assert!(screen.contains("original_price") && screen.contains("staged_price"));
    assert!(!screen.contains("disk_only") && !screen.contains("unsaved_only"));
    assert_ne!(w.active_document_id(), source);

    let index = fs::read(root.join(".git/index")).unwrap();
    let mut search = SearchWorker::default();
    for key in "/staged_price\n".chars() {
        match keys(&mut w, &key.to_string()) {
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
    let (_, start) = frame_with_cursor(&mut w, 139, 20);
    keys(&mut w, "l");
    assert_eq!(
        frame_with_cursor(&mut w, 139, 20).1,
        Position::new(start.x + 1, start.y)
    );
    assert!(keys(&mut w, "hviwy").is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "staged_price");
    keys(&mut w, "x");
    assert!(w.message.contains("read-only"));
    assert!(keys(&mut w, ":w\ng.").is_none());
    assert_eq!(fs::read_to_string(&path).unwrap(), "disk_only\n");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    assert!(frame(&mut w, 139, 20).contains("staged_price"));
    diff(&mut w, "]f").await;
    assert!(frame(&mut w, 139, 20).contains("already staged"));
    git(&root, &["add", "src/price.txt"]);
    w.refresh_git_diffs();
    let update = w.next_git_diff_update().unwrap();
    w.finish_git_diff(update.run().await);
    assert!(frame(&mut w, 139, 20).contains("already staged"));
    diff(&mut w, "[f").await;
    assert!(frame(&mut w, 139, 20).contains("disk_only"));
    keys(&mut w, "q");
    assert_eq!(w.active_document_id(), source);
    assert!(w.document.snapshot().to_string().contains("unsaved_only"));
}

#[tokio::test]
async fn staging_and_external_return_refresh_the_list_without_moving_the_comparison_or_sidebar() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "to stage\n").unwrap();
    fs::write(root.join("z.txt"), "z\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiffall\n").await;
    let source = w.active_document_id();
    w.handle(Input::Control('h'));
    project_stage(&mut w, " ga").await;
    assert!(
        !w.reviewing_git_stage(),
        "automatic scope must not force a review"
    );
    assert!(w.message.contains("--staged"), "{}", w.message);
    git(&root, &["diff", "--quiet"]);
    git(&root, &["ls-files", "--error-unmatch", "z.txt"]);
    let list = w.next_git_diff_update().unwrap();
    assert!(!w.diff_tree_loading());
    w.finish_git_diff(list.run().await);
    let live = w.next_git_diff_update().unwrap();
    w.finish_git_diff(live.run().await);
    w.message.clear();
    let screen = frame(&mut w, 139, 20);
    assert!(
        screen.contains("No unstaged changes") && screen.contains("to stage"),
        "{screen}"
    );
    assert_eq!(w.active_document_id(), source);
    fs::write(root.join("z.txt"), "external\n").unwrap();
    w.refresh_git_diffs();
    let list = w.next_git_diff_update().unwrap();
    w.finish_git_diff(list.run().await);
    w.handle(Input::Control('h'));
    fs::write(root.join("a.txt"), "appears before z\n").unwrap();
    w.refresh_git_diffs();
    let list = w.next_git_diff_update().unwrap();
    w.finish_git_diff(list.run().await);
    let (screen, caret) = frame_with_cursor(&mut w, 139, 20);
    assert!(
        screen.contains("a.txt") && screen.contains("to stage"),
        "{screen}"
    );
    assert!(
        screen
            .lines()
            .nth(caret.y as usize)
            .unwrap()
            .contains("z.txt")
    );
    assert!(caret.x < 34);
    assert_eq!(w.active_document_id(), source);
    fs::write(root.join("another.txt"), "not staged\n").unwrap();
    diff(&mut w, ":e\n").await;
    let (screen, after_reload) = frame_with_cursor(&mut w, 139, 20);
    assert!(screen.contains("another.txt"));
    assert!(after_reload.x < 34);
    assert!(
        screen
            .lines()
            .nth(after_reload.y as usize)
            .unwrap()
            .contains("z.txt")
    );
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.document.snapshot().to_string(), "to stage\n");
}

#[tokio::test]
async fn bottom_shell_returns_to_changes_and_refreshes_the_list() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    fs::write(&path, "disk change\n").unwrap();
    fs::write(root.join("z.txt"), "new file\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiffall\n").await;
    keys(&mut w, "iLIVE-\x1b");
    w.handle(Input::Control('h'));
    let (screen, caret) = frame_with_cursor(&mut w, 88, 23);
    assert!(
        screen.contains("CHANGES") && screen.contains("z.txt"),
        "{screen}"
    );
    let comparison = w.active_pane();
    w.handle(Input::Control('/'));
    assert!(w.terminal_input_mode());
    assert_ne!(w.active_pane(), comparison);
    git(&root, &["add", "z.txt"]);
    w.handle(Input::Control('/'));
    assert!(!w.terminal_input_mode());
    assert_eq!(w.active_pane(), comparison);
    let list = w.next_git_diff_update().unwrap();
    w.finish_git_diff(list.run().await);
    let (screen, after) = frame_with_cursor(&mut w, 88, 23);
    assert_eq!(after, caret);
    assert!(
        screen.contains("CHANGES") && screen.contains("LIVE-disk change"),
        "{screen}"
    );
    assert!(!screen.contains("z.txt"), "{screen}");
}

#[tokio::test]
async fn staged_only_is_empty_and_a_newer_open_cancels_a_stale_diff() {
    let (_dir, root) = fixture();
    let mut w = Workspace::open(&root.join("staged-only.txt")).unwrap();
    assert!(keys(&mut w, ":gitdiff --tree --no-tree\n").is_none());
    assert!(w.message.contains("Conflicting"));
    w.handle(Input::Control('c'));
    let pending = request(&mut w, ":gitdiff\n");
    open_file(&mut w, &root.join("src/price.txt"));
    w.finish_git_diff(pending.run().await);
    assert_eq!(w.tab_count(), 1);
    assert_eq!(
        w.document.path(),
        Some(root.join("src/price.txt").as_path())
    );
    open_file(&mut w, &root.join("staged-only.txt"));
    diff(&mut w, ":gitdiff --unified\n").await;
    assert!(frame(&mut w, 160, 16).contains("No unstaged text changes"));
}

#[tokio::test]
async fn command_prompt_from_quickfix_cannot_edit_or_close_the_diff_behind_it() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let disk = fs::read(&path).unwrap();
    fs::write(
        &path,
        String::from_utf8_lossy(&disk).replace("original_fee", "working_fee"),
    )
    .unwrap();
    let disk = fs::read(&path).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    diff(&mut w, ":gitdiff --here --tree --unified\n").await;
    keys(&mut w, "gg0iUNSAVED_\x1b");
    assert!(w.document.is_dirty());
    let Some(Effect::Picker(query)) = keys(&mut w, "s/working_fee\n") else {
        panic!("expected project search: {}", w.message);
    };
    let mut work = Some(Effect::Picker(query));
    while let Some(effect) = work {
        let Effect::Picker(request) = effect else {
            panic!("expected picker work");
        };
        work = w.finish_picker(request.run());
    }
    w.handle(Input::Control('q'));
    w.handle(Input::Char('Q'));
    frame(&mut w, 140, 24);
    w.handle(Input::Control('h')); // Focus the diff's changed-file tree.
    assert!(frame(&mut w, 140, 24).contains("CHANGES"));
    w.handle(Input::Control('q'));
    assert!(frame(&mut w, 140, 24).contains("[Quickfix List]"));
    assert!(keys(&mut w, "@:").is_none()); // Repeating :gitdiff cannot bypass Quickfix focus.
    assert!(w.message.contains("Focus an editor"));
    assert!(matches!(
        keys(&mut w, ":health\n"),
        Some(Effect::ToolHealth { .. })
    ));
    w.handle(Input::Escape);
    assert!(matches!(
        keys(&mut w, "@:"),
        Some(Effect::ToolHealth { .. })
    ));
    w.handle(Input::Escape);
    let unexpected_path = root.join("unexpected.txt");
    for command in [
        ":e!\n".into(),
        ":bd!\n".into(),
        ":w\n".into(),
        format!(":w {}\n", unexpected_path.display()),
    ] {
        assert!(keys(&mut w, &command).is_none());
        assert!(w.message.contains("Focus an editor"));
        assert!(w.document.is_dirty());
        assert_eq!(fs::read(&path).unwrap(), disk);
        w.handle(Input::Control('c'));
    }
    assert!(!unexpected_path.exists());
    assert!(frame(&mut w, 140, 24).contains("[Quickfix List]"));
    keys(&mut w, ":q\n");
    let screen = frame(&mut w, 140, 24);
    assert!(!screen.contains("Quickfix"));
    assert!(screen.contains("Index →"));
    assert!(w.document.is_dirty());

    w.handle(Input::Control('q'));
    frame(&mut w, 140, 24);
    if let Some(Effect::Open(request)) = w.handle(Input::Enter) {
        w.finish_open(request.read(None));
    }
    let (screen, cursor) = frame_with_cursor(&mut w, 140, 24);
    assert!(screen.lines().last().unwrap().contains("NORMAL"));
    assert!(cursor.x > 34);
    assert_eq!(w.document.path(), Some(path.as_path()));
    assert_eq!(w.document.line(w.cursor_line()), "working_fee");
}

#[tokio::test]
async fn stale_updates_do_not_replace_live_text_and_both_layouts_save() {
    let (_dir, root) = fixture();
    let path = root.join("src/price.txt");
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let document = w.active_document_id();
    diff(&mut w, ":gitdiff --here\n").await;
    frame(&mut w, 140, 20);
    keys(&mut w, "gg0iWIDE_\x1b");
    let stale = w.next_git_diff_update().unwrap();
    frame(&mut w, 80, 16);
    keys(&mut w, "0iNARROW_\x1b");
    w.finish_git_diff(stale.run().await);
    let screen = frame(&mut w, 80, 16);
    assert!(screen.contains("NARROW_WIDE_") && screen.contains("Updating…"));
    let current = w.next_git_diff_update().unwrap();
    w.finish_git_diff(current.run().await);
    assert!(!frame(&mut w, 140, 20).contains("Updating…"));
    for (width, text) in [(80, "narrow"), (140, "wide")] {
        frame(&mut w, width, 20);
        keys(&mut w, &format!("Go{text}\x1b"));
        let Some(Effect::Save {
            request,
            quit_after,
        }) = keys(&mut w, ":w\n")
        else {
            panic!("ordinary file save expected");
        };
        w.finish_pane_save(document, w.active_pane(), request.write(), quit_after);
        assert!(!w.document.is_dirty());
        assert!(fs::read_to_string(&path).unwrap().contains(text));
        assert_eq!(w.active_document_id(), document);
    }
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}
