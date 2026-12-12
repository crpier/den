use den::{
    editing::Input,
    terminal_ui,
    workspace::{Effect, Workspace},
};
use ratatui::{Terminal, backend::TestBackend};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn keys(workspace: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for ch in sequence.chars() {
        if let Some(next) = workspace.handle(match ch {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x16' => Input::Control('v'),
            '\x17' => Input::Control('w'),
            _ => Input::Char(ch),
        }) {
            assert!(effect.is_none(), "unexpected second effect");
            effect = Some(next);
        }
    }
    effect
}

async fn finish(workspace: &mut Workspace, effect: Option<Effect>) {
    let Some(Effect::Explorer(request)) = effect else {
        panic!("expected explorer request: {}", workspace.message);
    };
    workspace.finish_explorer(request.run().await);
}

fn project() -> (tempfile::TempDir, PathBuf, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    git(&root, &["init", "-q"]);
    for (name, text) in [("old_a.txt", "A"), ("old_b.txt", "B")] {
        fs::write(root.join(name), text).unwrap();
    }
    let workspace = Workspace::open(&root.join("old_a.txt")).unwrap();
    (dir, root, workspace)
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn open(workspace: &mut Workspace, command: &str) {
    let effect = keys(workspace, command);
    finish(workspace, effect).await;
}

fn contents(workspace: &Workspace) -> String {
    workspace.document.snapshot().to_string()
}

#[tokio::test]
async fn block_renames_are_pending_until_a_confirmed_write() {
    let (_dir, root, mut w) = project();
    let file = w.active_document_id();
    open(&mut w, " E").await;
    let explorer = w.active_document_id();
    assert_ne!(file, explorer);
    assert_eq!(contents(&w), "· old_a.txt\n· old_b.txt");
    keys(&mut w, "\x16j3ld");
    assert_eq!(contents(&w), "· a.txt\n· b.txt");
    assert!(root.join("old_a.txt").exists());
    assert!(!root.join("a.txt").exists());
    keys(&mut w, "]b[b");
    assert_eq!(w.active_document_id(), explorer);
    keys(&mut w, ":w\n\x1b");
    assert!(root.join("old_a.txt").exists());
    keys(&mut w, ":w\n");
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let frame = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(frame.contains("old_a.txt → a.txt"));
    assert!(frame.contains("old_b.txt → b.txt"));
    let apply = keys(&mut w, "\n");
    finish(&mut w, apply).await;
    assert!(!w.document.is_dirty());
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "A");
    assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "B");
    assert!(!root.join("old_a.txt").exists());
}

#[tokio::test]
async fn an_existing_destination_or_dirty_buffer_blocks_the_batch() {
    let (_dir, root, mut w) = project();
    keys(&mut w, "i!\x1b");
    open(&mut w, " E").await;
    keys(&mut w, "\x16j3ld:w\n");
    assert!(keys(&mut w, "\n").is_none());
    assert!(w.message.contains("unsaved edits"));
    keys(&mut w, "]bu[b");
    fs::write(root.join("b.txt"), "existing destination").unwrap();
    let apply = keys(&mut w, ":w\n\n");
    finish(&mut w, apply).await;
    assert!(w.message.contains("Destination exists"));
    assert_eq!(
        fs::read_to_string(root.join("b.txt")).unwrap(),
        "existing destination"
    );
    assert!(root.join("old_a.txt").exists());
    assert_eq!(contents(&w), "· a.txt\n· b.txt");
}

#[tokio::test]
async fn explorer_left_split_spans_the_tab_and_refocuses_without_duplication() {
    let (_dir, _, mut w) = project();
    keys(&mut w, ":split\n");
    let original = w.active_pane();
    let original_document = w.active_document_id();
    w.layout_panes(100, 25);
    open(&mut w, " e").await;
    let left = w.active_pane();
    let explorer = w.active_document_id();
    let areas = w.layout_panes(100, 25);
    let sidebar = areas.iter().find(|(id, _)| *id == left).unwrap().1;
    assert_eq!((sidebar.x, sidebar.y, sidebar.height), (0, 0, 25));
    assert!((18..50).contains(&sidebar.width));
    assert!(
        areas
            .iter()
            .filter(|(id, _)| *id != left)
            .all(|(_, area)| area.x > sidebar.width)
    );
    keys(&mut w, "\x17l");
    assert!(keys(&mut w, " e").is_none());
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.pane_count(), 3);
    keys(&mut w, "dd:q\n");
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.active_document_id(), original_document);
    keys(&mut w, "]b");
    assert_eq!(w.active_document_id(), explorer);
    assert!(contents(&w).starts_with("× old_a.txt"));
    assert!(w.pane_content(original).is_some());
}

#[tokio::test]
async fn explorer_sidebar_follows_a_checkout_visit_without_losing_the_previous_plan() {
    let (_a, a, mut w) = project();
    let (_b, b, _) = project();
    let other = b.join("bravo.txt");
    fs::write(&other, "bravo\n").unwrap();
    w.layout_panes(44, 15);
    open(&mut w, " e").await;
    let sidebar = w.active_pane();
    keys(&mut w, "dd\x17l");

    open_file(&mut w, &other);
    open(&mut w, " e").await;
    assert_eq!((w.active_pane(), w.pane_count()), (sidebar, 2));
    assert!(contents(&w).contains("bravo.txt"));
    assert!(!w.document.is_dirty());

    keys(&mut w, "\x17l");
    open_file(&mut w, &a.join("old_a.txt"));
    assert!(keys(&mut w, " e").is_none());
    assert_eq!((w.active_pane(), w.pane_count()), (sidebar, 2));
    assert!(w.document.is_dirty());
    assert!(contents(&w).starts_with("× old_a.txt"));
    assert!(a.join("old_a.txt").exists());
}

#[tokio::test]
async fn explorer_expands_folders_and_guards_structural_text_and_stale_files() {
    let (_dir, root, mut w) = project();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/mod.rs"), "fn example() {}\n").unwrap();
    open(&mut w, " E").await;
    assert!(contents(&w).starts_with("▸ src"));
    open(&mut w, "\n").await;
    assert!(contents(&w).starts_with("▾ src\n  · mod.rs"));
    keys(&mut w, "dd");
    assert!(!w.document.is_dirty());
    keys(&mut w, "j0i/\x1b");
    assert!(!w.document.is_dirty());
    keys(&mut w, "0ciwrenamed\x1b");
    assert!(contents(&w).contains("renamed.rs"));
    fs::write(root.join("src/mod.rs"), "changed externally\n").unwrap();
    let apply = keys(&mut w, ":w\n\n");
    finish(&mut w, apply).await;
    assert!(w.message.contains("Source changed"));
    assert!(!Path::new(&root.join("src/renamed.rs")).exists());
}

#[tokio::test]
async fn opening_a_file_from_the_sidebar_keeps_the_tree_and_pending_edits() {
    let (_dir, root, mut w) = project();
    let editor = w.active_pane();
    open(&mut w, " e").await;
    let explorer = w.active_document_id();
    let tree = w.active_pane();
    let Some(Effect::Open(request)) = keys(&mut w, "ddj\n") else {
        panic!("expected file open");
    };
    assert_eq!(w.active_pane(), tree);
    w.finish_open(request.read(None));
    assert_eq!(w.active_pane(), editor);
    assert_eq!(w.document.path(), Some(root.join("old_b.txt").as_path()));
    keys(&mut w, " e");
    assert_eq!(w.active_document_id(), explorer);
    assert!(contents(&w).starts_with("× old_a.txt"));
    open(&mut w, ":e!\n").await;
    assert!(!w.document.is_dirty());
    assert!(contents(&w).starts_with("· old_a.txt"));
    assert!(root.join("old_a.txt").exists());
}

#[tokio::test]
async fn explorer_filters_git_ignores_and_paints_status_without_editing_the_listing() {
    let (_dir, root, mut w) = project();
    let src = root.join("src");
    for dir in [&src, &root.join("build"), &root.join("tracked-dir")] {
        fs::create_dir(dir).unwrap();
    }
    for (path, text) in [
        (".gitignore", "/build/\n/tracked-dir/\n*.log\n"),
        (".git/info/exclude", "/local.txt\n"),
        (".git/global-ignore", "global.txt\n"),
        ("build/result.txt", "ignored"),
        ("local.txt", "ignored"),
        ("global.txt", "ignored"),
        (":result.log", "ignored"),
        ("src/.gitignore", "!keep.log\n"),
        ("src/keep.log", "untracked but visible"),
        ("src/main.rs", "fn main() {}\n"),
        ("tracked-dir/keep.log", "force added"),
        ("tracked-dir/drop.log", "ignored"),
    ] {
        fs::write(root.join(path), text).unwrap();
    }
    git(
        &root,
        &["config", "core.excludesFile", ".git/global-ignore"],
    );
    git(&root, &["add", "-f", "src/main.rs", "tracked-dir/keep.log"]);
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
        src.join("main.rs"),
        "fn main() { println!(\"changed\"); }\n",
    )
    .unwrap();
    git(&root, &["add", "old_a.txt"]);
    let index = fs::read(root.join(".git/index")).unwrap();
    open(&mut w, " E").await;
    for hidden in ["build", "local.txt", "global.txt", ":result.log"] {
        assert!(!contents(&w).contains(hidden), "listed ignored {hidden}");
    }
    open(&mut w, "\n").await;
    assert!(contents(&w).contains("· keep.log\n  · main.rs"));
    open(&mut w, "4j\n").await;
    assert!(contents(&w).contains("▾ tracked-dir\n  · keep.log"));
    assert!(!contents(&w).contains("drop.log"));
    assert!(!w.document.is_dirty());

    let mut term = Terminal::new(TestBackend::new(80, 20)).unwrap();
    term.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let frame = term.backend().buffer();
    let check = |name: &str, icon: &str, badge: &str, color| {
        let row = frame
            .content
            .chunks(80)
            .skip(1)
            .find(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .contains(name)
            })
            .unwrap();
        let text = row.iter().map(|cell| cell.symbol()).collect::<String>();
        assert!(text.contains(&format!("{icon} {name}")), "{text}");
        assert_eq!(row[78].symbol(), badge);
        let first = text[..text.find(name).unwrap()].chars().count();
        assert_eq!(row[first].fg, color);
    };
    let theme = den::theme::Theme::MACCHIATO;
    check("main.rs", "", "○", theme.git.changed.into());
    check(
        "old_a.txt",
        "󰈙",
        "●",
        theme.virtual_text.hint_foreground.into(),
    );
    check("old_b.txt", "󰈙", "?", theme.picker_muted.into());
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);

    fs::write(root.join(".gitignore"), "/build/\nold_a.txt\nold_b.txt\n").unwrap();
    open(&mut w, ":e\n").await;
    assert!(contents(&w).contains("old_a.txt"));
    assert!(!contents(&w).contains("old_b.txt"));
}

#[tokio::test]
async fn new_rows_are_undoable_and_only_created_after_review() {
    let (_dir, root, mut w) = project();
    fs::create_dir(root.join("src")).unwrap();
    open(&mut w, " E").await;
    keys(&mut w, "ohello.rs\x1bOassets\x1b");
    assert!(contents(&w).contains("  + hello.rs\n  ⊞ assets"));
    keys(&mut w, "u");
    assert!(!contents(&w).contains("assets"));
    w.handle(Input::Control('r'));
    assert!(contents(&w).contains("⊞ assets"));
    keys(&mut w, ":w\n");
    let mut tiny = Terminal::new(TestBackend::new(17, 4)).unwrap();
    tiny.draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let screen = tiny
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("Resize or Esc"), "{screen}");
    assert!(keys(&mut w, "\n").is_none());
    assert!(!root.join("src/hello.rs").exists());
    let mut term = Terminal::new(TestBackend::new(90, 20)).unwrap();
    term.draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let screen = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("New file  src/hello.rs"));
    assert!(screen.contains("New dir   src/assets/"));
    keys(&mut w, "jg");
    assert_eq!(w.cursor_line(), 2);
    assert!(!root.join("src/hello.rs").exists());
    assert!(!root.join("src/assets").exists());
    keys(&mut w, ":w\n");
    assert!(keys(&mut w, "\n").is_none()); // The replacement plan has not been painted.
    term.draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    open(&mut w, "\n").await;
    assert!(!w.document.is_dirty(), "{}", w.message);
    assert_eq!(fs::read(root.join("src/hello.rs")).unwrap(), b"");
    assert!(root.join("src/assets").is_dir());
    assert!(contents(&w).contains("  · hello.rs\n  ▸ assets"));
}

#[tokio::test]
async fn browsing_pins_pending_rows_and_keeps_their_original_identities() {
    let (_dir, root, mut w) = project();
    for dir in ["one", "two"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("item"), "before").unwrap();
    }
    open(&mut w, " E").await;
    open(&mut w, "\n").await;
    keys(&mut w, "jcwrenamed\x1boextra\x1bGddgg");
    fs::write(root.join("one/item"), "replaced").unwrap();
    open(&mut w, "\n").await;
    assert!(contents(&w).starts_with("▸ one"));
    assert!(contents(&w).contains("· renamed"));
    assert!(contents(&w).contains("+ extra"));
    assert!(contents(&w).contains("× old_b.txt"));
    open(&mut w, "3j\n").await;
    assert!(contents(&w).contains("▾ two\n  · item"));
    open(&mut w, "gg\n").await;
    open(&mut w, ":w\n\n").await;
    assert!(w.message.contains("Source changed"), "{}", w.message);
    assert!(!root.join("one/extra").exists());
    assert!(root.join("old_b.txt").exists());
    keys(&mut w, "uuu");
    assert!(!w.document.is_dirty());
    assert!(!contents(&w).contains("extra"));
    assert!(contents(&w).contains("· old_b.txt"));
}

#[tokio::test]
async fn creation_rejects_reserved_names_duplicates_collisions_and_symlink_parents() {
    let (_dir, root, mut w) = project();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    open(&mut w, " E").await;
    keys(&mut w, "o.git\x1b:w\n");
    assert!(w.message.contains("Invalid name"));
    keys(&mut w, "u");
    open(&mut w, "oa\x1bOa\x1b:w\n\n").await;
    assert!(w.message.contains("Duplicate destination"), "{}", w.message);
    assert!(!root.join("src/a").exists());
    open(&mut w, "uuGoown\x1boold_a.txt\x1b:w\n\n").await;
    assert!(w.message.contains("Destination exists"), "{}", w.message);
    assert_eq!(fs::read(root.join("old_a.txt")).unwrap(), b"A");
    assert!(!root.join("own").exists());
    keys(&mut w, "uuggooutside\x1b:w\n");
    fs::remove_dir(root.join("src")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("src")).unwrap();
    open(&mut w, "\n").await;
    assert!(w.message.contains("symlink"), "{}", w.message);
    assert!(!outside.path().join("outside").exists());
}

#[tokio::test]
async fn new_entries_work_in_an_empty_project() {
    let (_dir, root, mut w) = project();
    for file in ["old_a.txt", "old_b.txt"] {
        fs::remove_file(root.join(file)).unwrap();
    }
    open(&mut w, " E").await;
    assert!(w.document.is_empty());
    keys(&mut w, "otest\x1bu");
    assert!(w.document.is_empty());
    open(&mut w, "Osrc\x1b:w\n\n").await;
    assert!(root.join("src").is_dir(), "{}", w.message);
}

fn nested_file(root: &Path) -> PathBuf {
    let directory = root.join("src/checkout");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("price.rs");
    fs::write(&path, "fn price() {}\n").unwrap();
    path
}

fn open_file(w: &mut Workspace, path: &Path) {
    let Some(Effect::Open(request)) = keys(w, &format!(":e {}\n", path.display())) else {
        panic!("expected file open: {}", w.message);
    };
    w.finish_open(request.read(None));
}

fn left_contains(w: &mut Workspace, pane: den::workspace::PaneId, text: &str) -> bool {
    w.pane_content(pane)
        .unwrap()
        .0
        .snapshot()
        .to_string()
        .contains(text)
}

#[tokio::test]
async fn the_focused_file_is_revealed_without_moving_the_tree_caret_or_other_tabs() {
    let (_dir, root, mut w) = project();
    let price = nested_file(&root);
    for i in 0..20 {
        fs::write(root.join(format!("src/checkout/a{i:02}.rs")), "").unwrap();
    }
    open(&mut w, " e").await;
    let left = w.active_pane();
    let first_tree = w.active_document_id();
    assert!(!left_contains(&mut w, left, "price.rs"));
    keys(&mut w, "\x17l");
    open_file(&mut w, &price);
    let editor = w.active_pane();
    let editor_caret = w.pane_content(editor).unwrap().1.cursor;
    let reply = w
        .next_explorer_follow()
        .expect("reveal nested file")
        .run()
        .await;
    w.finish_explorer(reply);
    assert_eq!(w.active_pane(), editor);
    assert_eq!(w.pane_content(editor).unwrap().1.cursor, editor_caret);
    assert!(left_contains(&mut w, left, "▾ src\n  ▾ checkout"));
    let (tree, view) = w.pane_content(left).unwrap();
    assert_eq!(
        tree.line_of(view.cursor),
        0,
        "tree's editing caret must stay on src"
    );

    let mut term = Terminal::new(TestBackend::new(100, 10)).unwrap();
    term.draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let selected = term.backend().buffer().content.chunks(100).find_map(|row| {
        let text = row
            .iter()
            .take(25)
            .map(|cell| cell.symbol())
            .collect::<String>();
        let offset = text.find("price.rs")?;
        Some(row[text[..offset].chars().count()].bg)
    });
    assert_eq!(
        selected,
        Some(den::theme::Theme::MACCHIATO.overlay_background.into())
    );
    assert!(w.next_explorer_follow().is_none());
    keys(&mut w, " e");
    assert!(keys(&mut w, "gf").is_none());
    assert_eq!(w.active_pane(), left);
    assert!(w.document.line(w.cursor_line()).ends_with("price.rs"));
    assert!(!w.document.is_dirty());
    keys(&mut w, "\x17l");
    assert_eq!(w.active_pane(), editor);
    assert_eq!(w.pane_content(editor).unwrap().1.cursor, editor_caret);

    keys(&mut w, ":tabnew\n");
    open_file(&mut w, &root.join("old_b.txt"));
    open(&mut w, " e").await;
    let second_left = w.active_pane();
    assert_ne!(w.active_document_id(), first_tree);
    keys(&mut w, "\x17l");
    assert!(w.next_explorer_follow().is_none());
    assert!(!left_contains(&mut w, second_left, "price.rs"));
    keys(&mut w, "gT");
    assert_eq!(w.active_pane(), editor);
    assert!(left_contains(&mut w, left, "price.rs"));
    assert!(w.next_explorer_follow().is_none());
}

#[tokio::test]
async fn follow_defers_rebuilding_a_dirty_tree_and_rejects_a_stale_reveal() {
    let (_dir, root, mut w) = project();
    let price = nested_file(&root);
    open(&mut w, " e").await;
    let left = w.active_pane();
    keys(&mut w, "jdd\x17l");
    open_file(&mut w, &price);
    assert!(w.next_explorer_follow().is_none());
    assert!(left_contains(&mut w, left, "× old_a.txt"));
    assert!(!left_contains(&mut w, left, "price.rs"));
    assert!(root.join("old_a.txt").exists());

    keys(&mut w, " eu\x17l");
    let request = w.next_explorer_follow().expect("reveal after undo");
    open_file(&mut w, &root.join("old_b.txt"));
    assert!(
        w.next_explorer_follow().is_none(),
        "visible files need no scan"
    );
    w.finish_explorer(request.run().await);
    assert!(!left_contains(&mut w, left, "price.rs"));
    open_file(&mut w, &price);
    let request = w.next_explorer_follow().expect("reveal new focus");
    w.finish_explorer(request.run().await);
    assert!(left_contains(&mut w, left, "price.rs"));
}

#[tokio::test]
async fn jumping_to_the_highlight_is_safe_with_pending_tree_edits() {
    let (_dir, root, mut w) = project();
    open(&mut w, " e").await;
    assert!(keys(&mut w, "gf").is_none());
    assert_eq!(w.cursor_line(), 0);
    assert!(w.message.contains("No highlighted file"));

    keys(&mut w, "dd\x17l");
    open_file(&mut w, &root.join("old_b.txt"));
    assert!(w.next_explorer_follow().is_none());
    keys(&mut w, " egf");
    assert_eq!(w.cursor_line(), 1);
    assert!(w.document.is_dirty());
    assert!(contents(&w).starts_with("× old_a.txt"));
    assert!(root.join("old_a.txt").exists());
}
