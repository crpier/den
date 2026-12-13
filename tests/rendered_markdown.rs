use den::{
    editing::{Input, Mode},
    terminal_ui,
    theme::Theme,
    workspace::{Effect, GitRefresh, Workspace},
};
use ratatui::{Terminal, backend::TestBackend};
use std::{path::Path, process::Command};

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for key in text.chars() {
        assert!(effect.is_none());
        effect = w.handle(if key == '\n' {
            Input::Enter
        } else {
            Input::Char(key)
        });
    }
    effect
}

fn open(w: &mut Workspace, command: &str) {
    let Some(Effect::Open(request)) = keys(w, command) else {
        panic!("expected a rendered open: {}", w.message);
    };
    w.finish_open(request.read(None));
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn git_request(w: &Workspace) -> GitRefresh {
    w.git_refresh(w.git_snapshot().unwrap()).unwrap()
}

#[tokio::test]
async fn reader_signs_and_counted_jumps_include_unsaved_edits() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let path = root.join("guide.md");
    git(root, &["init", "-q"]);
    let staged = "Gone at top\n\n# Intro\n\n**First**\nuntouched\nlast\n\n```txt\nold code\n```\n\n[ref]: ./one\n\nDeletion anchor\nremoved below\n\n# End\n";
    std::fs::write(&path, staged).unwrap();
    git(root, &["add", "--", "guide.md"]);
    let saved = "# Intro\n\n**Updated**\nuntouched\nnew last\n\n```text\nold code\n```\n\n[ref]: ./two\n\nDeletion anchor\n\n# End\n\nAdded paragraph\n";
    std::fs::write(&path, saved).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "17GA unsaved source edit");
    w.handle(Input::Escape);
    let source = w.active_document_id();
    let source_position = w.view.cursor;
    open(&mut w, "gm");
    let reader = w.active_document_id();
    let request = git_request(&w);
    w.finish_git_refresh(request.run().await);
    let line = |w: &Workspace| w.document.line(w.cursor_line());

    let mut terminal = Terminal::new(TestBackend::new(72, 22)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let signs: Vec<_> = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter_map(|cell| {
            matches!(cell.symbol(), "▔" | "▁" | "┃" | "~").then_some((cell.symbol(), cell.fg))
        })
        .collect();
    assert_eq!(
        signs,
        [
            ("▔", Theme::MACCHIATO.git.deleted.into()),
            ("┃", Theme::MACCHIATO.git.changed.into()),
            ("▁", Theme::MACCHIATO.git.deleted.into()),
            ("┃", Theme::MACCHIATO.git.added.into()),
        ]
    );
    keys(&mut w, "gg]c");
    assert_eq!(line(&w), "Updated untouched new last");
    keys(&mut w, "2]c");
    assert_eq!(line(&w), "Added paragraph unsaved source edit");
    keys(&mut w, "2[c");
    assert_eq!(line(&w), "Updated untouched new last");
    keys(&mut w, "[c");
    assert_eq!(line(&w), "Intro");
    keys(&mut w, "[c");
    assert_eq!(line(&w), "Added paragraph unsaved source edit");
    assert_eq!(w.cursor_column(), 0);
    for key in ["g.", "g,", "g/", "dih", ":w\n"] {
        assert!(keys(&mut w, key).is_none());
        assert_eq!(w.message, "Rendered Markdown is read-only");
        assert_eq!(line(&w), "Added paragraph unsaved source edit");
    }
    assert_eq!(git(root, &["show", ":guide.md"]), staged.as_bytes());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);

    // A changed index replaces signs for the very same reader revision.
    git(root, &["add", "--", "guide.md"]);
    let request = git_request(&w);
    w.finish_git_refresh(request.run().await);
    keys(&mut w, "gg]c");
    assert_eq!(line(&w), "Added paragraph unsaved source edit");
    assert!(keys(&mut w, "gm").is_none());
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.view.cursor, source_position);
    assert!(w.document.is_dirty());
    assert!(
        w.document
            .snapshot()
            .to_string()
            .contains("unsaved source edit")
    );
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), reader);
    assert_eq!(line(&w), "Added paragraph unsaved source edit");
}

#[tokio::test]
async fn reader_discards_stale_signs_after_same_text_is_reprojected() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let path = root.join("guide.md");
    git(root, &["init", "-q"]);
    let staged = "First\n\n**Same**\n";
    std::fs::write(&path, staged).unwrap();
    git(root, &["add", "--", "guide.md"]);
    std::fs::write(&path, "First\n\n__Same__\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    open(&mut w, "gm");
    let reader = w.active_document_id();
    let old_snapshot = w.git_snapshot().unwrap();
    let stale = git_request(&w).run().await;
    std::fs::write(&path, staged).unwrap();

    // The open reader does not reread disk when Git polls the index.
    let request = git_request(&w);
    w.finish_git_refresh(request.run().await);
    keys(&mut w, "]c");
    assert_eq!(w.document.line(w.cursor_line()), "Same");
    let text = w.document.snapshot();
    assert!(keys(&mut w, "gm").is_none());
    keys(&mut w, "3G0r*lr*");
    keys(&mut w, "$r*hr*");
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), reader);
    assert_eq!(w.document.snapshot(), text);
    assert!(w.git_refresh(old_snapshot).is_none());
    let request = git_request(&w);
    w.finish_git_refresh(request.run().await);
    w.finish_git_refresh(stale);
    keys(&mut w, "gg]c");
    assert_eq!(w.cursor_line(), 0);
    assert_eq!(w.message, "No Git hunks in this buffer");
}

#[test]
fn heading_jumps_respect_levels_counts_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "# Title\n\n![Photo](missing.png)\n\nFirst **H2**\n----------\n\n### Alpha\n\n```md\n## Not a heading\n```\n\n## Second H2\n\n### Beta\n\n###### Deep\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    open(&mut w, "gm");
    let assert_heading = |w: &Workspace, expected: &str| {
        assert_eq!(w.document.line(w.cursor_line()), expected);
        assert_eq!(w.cursor_column(), 0);
    };
    keys(&mut w, "]]");
    assert_heading(&w, "First H2");
    keys(&mut w, "]2");
    assert_heading(&w, "Second H2");
    w.handle(Input::Control('o'));
    assert_heading(&w, "First H2");
    keys(&mut w, "2]3");
    assert_heading(&w, "Beta");
    keys(&mut w, "[[");
    assert_heading(&w, "Second H2");
    keys(&mut w, "2[[");
    assert_heading(&w, "First H2");
    keys(&mut w, "]6");
    assert_heading(&w, "Deep");
    keys(&mut w, "]6");
    assert_eq!(w.message, "No next H6 heading");
    keys(&mut w, "2[2");
    assert_heading(&w, "First H2");
    keys(&mut w, "3l[1");
    assert_heading(&w, "Title");
}

#[test]
fn outline_search_displays_levels_and_lands_in_the_same_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(
        &path,
        "Intro\n\n## Install\n\n### **Linux** setup\n\n### macOS setup",
    )
    .unwrap();
    let mut w = Workspace::open(&path).unwrap();
    open(&mut w, "gm");
    let reader = w.active_document_id();
    assert!(keys(&mut w, "sh").is_none());
    let picker = w.picker().unwrap();
    assert_eq!(picker.title(), "Markdown headings");
    assert_eq!(picker.len(), 3);
    assert_eq!(picker.label(0), Some("H2  Install"));
    assert_eq!(picker.label(1), Some("H3  Linux setup"));
    let mut effect = None;
    for key in "Linux".chars() {
        effect = w.handle(Input::Char(key));
    }
    let Some(Effect::Picker(request)) = effect else {
        panic!("expected a filter request")
    };
    w.finish_picker(request.run());
    assert_eq!(w.picker().unwrap().len(), 1);
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.picker().is_none());
    assert_eq!(w.active_document_id(), reader);
    assert_eq!(w.document.line(w.cursor_line()), "Linux setup");
    let Some(Effect::Picker(request)) = keys(&mut w, "sr") else {
        panic!("outline not resumed")
    };
    w.finish_picker(request.run());
    assert_eq!(w.picker().unwrap().query(), "Linux");
    w.handle(Input::Control('c'));
    w.handle(Input::Control('o'));
    assert_eq!(w.document.line(w.cursor_line()), "Intro");
}

#[test]
fn source_markdown_navigation_and_outline_use_live_text_without_opening_reader() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.markdown");
    let saved = "Intro\r\n\r\nFirst **topic**\r\n---------------\r\n\r\n### Alpha\r\n\r\n```md\r\n## Not a heading\r\n```\r\n\r\n## Second topic\r\n";
    std::fs::write(&path, saved).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_document_id();
    keys(&mut w, "]]");
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 0));
    keys(&mut w, "]2");
    assert_eq!((w.cursor_line(), w.cursor_column()), (11, 0));
    keys(&mut w, "[2");
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 0));
    keys(&mut w, "Go### Unsaved heading");
    w.handle(Input::Escape);
    keys(&mut w, "gg2]3");
    assert_eq!(w.document.line(w.cursor_line()), "### Unsaved heading");
    w.handle(Input::Control('o'));
    assert_eq!(w.cursor_line(), 0);
    keys(&mut w, "sh");
    let picker = w.picker().unwrap();
    assert_eq!(picker.len(), 4);
    assert_eq!(picker.label(0), Some("H2  First topic"));
    assert_eq!(picker.label(3), Some("H3  Unsaved heading"));
    w.handle(Input::Up);
    w.handle(Input::Enter);
    assert!(w.picker().is_none());
    assert_eq!(w.document.line(w.cursor_line()), "### Unsaved heading");
    assert_eq!(w.active_document_id(), source);
    assert!(w.document.is_dirty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
}

#[test]
fn markdown_heading_keymaps_do_not_enable_media_keys_in_source() {
    let dir = tempfile::tempdir().unwrap();
    for (name, markdown, rendered) in [
        ("notes.md", true, false),
        ("reader.md", true, true),
        ("notes.txt", false, false),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, "# Title\n\n## Heading").unwrap();
        let mut w = Workspace::open(&path).unwrap();
        if rendered {
            open(&mut w, "gm");
        }
        keys(&mut w, "sk");
        let picker = w.picker().unwrap();
        let has_mapping = |mapping| {
            (0..picker.len())
                .filter_map(|row| picker.keymap(row))
                .any(|key| key.mapping == mapping)
        };
        assert_eq!(has_mapping("sh"), markdown);
        assert_eq!(has_mapping("]]"), markdown);
        assert_eq!(has_mapping("]i"), rendered);
        assert_eq!(has_mapping("K"), rendered);
        w.handle(Input::Control('c'));
        if !markdown {
            keys(&mut w, "]]sh");
            assert!(w.picker().is_none());
            assert_eq!(w.cursor_line(), 0);
        }
    }
}

#[test]
fn video_jumps_are_distinct_from_images_and_missing_media_is_safe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "Start\n\n![Photo](missing.png)\n\n<video src=\"missing.mp4\"></video>\n\n[Link only](missing.mp4)\n\n<video src=\"https://example.invalid/never.mov\"></video>").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    open(&mut w, "gm");
    keys(&mut w, "2]v");
    assert_eq!(w.cursor_line(), 4);
    keys(&mut w, "[v\n");
    assert_eq!(w.cursor_line(), 2);
    assert!(w.message.starts_with("Video unavailable"));
    keys(&mut w, "[i");
    assert_eq!(w.cursor_line(), 1);
    keys(&mut w, "]i");
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(w.message, "No next image");
}

#[test]
fn rendering_aligns_once_to_live_source_and_keeps_two_independent_positions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "# Heading\n\nA **bold** line.\n\nLast line.\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_document_id();
    w.layout_panes(64, 7);
    keys(&mut w, "GiUnsaved ");
    w.handle(Input::Escape);
    let editing = (w.cursor_line(), w.cursor_column());
    assert!(w.document.is_dirty());
    open(&mut w, ":render\n");
    let rendered = w.active_document_id();
    assert_ne!(rendered, source);
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.cursor_line(), 4);
    assert_eq!(
        w.document.snapshot().to_string(),
        "Heading\n\nA bold line.\n\nLast line. Unsaved"
    );
    assert!(w.document.path().is_none());
    assert!(keys(&mut w, "2k$dd").is_none());
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert_eq!(w.message, "Rendered Markdown is read-only");
    let reading = (w.cursor_line(), w.cursor_column());
    assert!(keys(&mut w, "gm").is_none());
    assert_eq!(w.active_document_id(), source);
    assert_eq!((w.cursor_line(), w.cursor_column()), editing);
    assert!(w.document.is_dirty());
    assert!(!std::fs::read_to_string(&path).unwrap().contains("Unsaved"));
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), rendered);
    assert_eq!((w.cursor_line(), w.cursor_column()), reading);
    assert!(keys(&mut w, ":render\n").is_none());
    std::fs::write(&path, "# Updated\n").unwrap();
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), rendered);
    assert!(w.document.snapshot().to_string().contains("Unsaved"));
    assert_eq!((w.cursor_line(), w.cursor_column()), reading);
}

#[test]
fn rejected_insert_and_change_tails_do_not_switch_buffers_or_quit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "# Saved").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "iDIRTY ");
    w.handle(Input::Escape);
    let source = w.document.snapshot();
    open(&mut w, "gm");
    let rendered = w.active_document_id();
    for attempt in ["i markdown", "iZQ", "2i mddZQ", "2cw mddZQ", "o mddZQ"] {
        assert!(keys(&mut w, attempt).is_none());
        assert_eq!(w.active_document_id(), rendered);
        assert_eq!(w.document.snapshot(), source);
        assert!(w.message.contains("read-only"), "{}", w.message);
        w.handle(Input::Escape);
    }
    keys(&mut w, "gm");
    assert_eq!(w.document.snapshot(), source);
    assert!(w.document.is_dirty());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "# Saved");
}

#[test]
fn a_reader_remembers_its_own_position_across_detours_and_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let other = dir.path().join("detour.txt");
    std::fs::write(&other, "Unrelated buffer").unwrap();
    let body = (1..=25)
        .map(|n| format!("Paragraph {n}\n\n"))
        .collect::<String>();
    std::fs::write(&path, format!("# Heading\n\n{body}")).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(110, 11);
    keys(&mut w, ":vsplit\n");
    open(&mut w, "gm");
    let rendered = w.active_document_id();
    keys(&mut w, "31G");
    let right = w.active_pane();
    w.handle(Input::Control('w'));
    keys(&mut w, "h");
    let left = w.active_pane();
    assert_ne!(left, right);
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), rendered);
    assert_eq!(w.cursor_line(), 0);
    keys(&mut w, "15G3l");
    keys(&mut w, "gm");
    open(&mut w, &format!(":e {}\n", other.display()));
    open(&mut w, &format!(":e {}\n", path.display()));
    keys(&mut w, "ggA");
    w.handle(Input::Paste("x".repeat(95)));
    w.handle(Input::Escape);
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), rendered);
    assert_eq!((w.cursor_line(), w.cursor_column()), (14, 3));
    w.handle(Input::Control('w'));
    keys(&mut w, "l");
    assert_eq!(w.active_pane(), right);
    assert_eq!((w.cursor_line(), w.cursor_column()), (30, 0));
}

#[test]
fn returning_from_a_reader_after_a_detour_restores_that_windows_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let other = dir.path().join("detour.txt");
    std::fs::write(&other, "Unrelated buffer").unwrap();
    let body = (1..=60)
        .map(|n| format!("Paragraph {n}\n\n"))
        .collect::<String>();
    std::fs::write(&path, body).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(110, 11);
    keys(&mut w, ":vsplit\n47G4lzt");
    let right = w.active_pane();
    let source = w.active_document_id();
    let source_top = w.pane_content(right).unwrap().1.top_line;
    assert_eq!((w.cursor_line(), w.cursor_column()), (46, 4));
    assert!(source_top > 0);
    open(&mut w, "gm");
    let rendered = w.active_document_id();
    keys(&mut w, "19G3lzz");
    let reader_top = w.pane_content(right).unwrap().1.top_line;
    open(&mut w, &format!(":e {}\n", other.display()));
    assert!(w.handle(Input::Control('6')).is_none());
    assert_eq!(w.active_document_id(), rendered);
    assert_eq!((w.cursor_line(), w.cursor_column()), (18, 3));
    assert_eq!(w.pane_content(right).unwrap().1.top_line, reader_top);
    keys(&mut w, ":render\n");
    assert_eq!(w.active_document_id(), source);
    assert_eq!((w.cursor_line(), w.cursor_column()), (46, 4));
    assert_eq!(w.pane_content(right).unwrap().1.top_line, source_top);
    w.handle(Input::Control('w'));
    keys(&mut w, "h");
    assert_ne!(w.active_pane(), right);
    assert_eq!(w.active_document_id(), source);
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
}

fn long_markdown(path: &std::path::Path) {
    let body = (1..=60)
        .map(|n| format!("Paragraph {n}\n\n"))
        .collect::<String>();
    std::fs::write(path, body).unwrap();
}

#[test]
fn splitting_the_reader_inherits_a_source_position_that_survives_a_detour() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    long_markdown(&path);
    let other = dir.path().join("detour.txt");
    std::fs::write(&other, "Unrelated buffer").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(110, 21);
    keys(&mut w, "47G4lzz");
    let top = w.pane_content(w.active_pane()).unwrap().1.top_line;
    open(&mut w, "gm");
    keys(&mut w, "19G3l:vsplit\n");
    let right = w.active_pane();
    open(&mut w, &format!(":e {}\n", other.display()));
    w.handle(Input::Control('6'));
    w.handle(Input::Control('w'));
    keys(&mut w, "hgm13G2l");
    assert_eq!((w.cursor_line(), w.cursor_column()), (12, 2));
    w.handle(Input::Control('w'));
    keys(&mut w, "l:render\n");
    assert_eq!(w.active_pane(), right);
    assert_eq!((w.cursor_line(), w.cursor_column()), (46, 4));
    assert_eq!(w.pane_content(right).unwrap().1.top_line, top);
}

#[test]
fn split_preview_coalesces_edits_without_following_source_scroll_or_accepting_stale_results() {
    use std::time::Instant;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    long_markdown(&path);
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(110, 15);
    keys(&mut w, "47G:vsplit\n");
    open(&mut w, "gm");
    assert_eq!(w.cursor_line(), 46);
    keys(&mut w, "21G3lzz");
    let reader = w.active_pane();
    let top = w.view.top_line;
    let now = Instant::now();
    assert!(w.next_markdown_update(now).0.is_none());
    w.handle(Input::Control('w'));
    keys(&mut w, "hggA draft");
    let due = w.next_markdown_update(now).1.unwrap();
    let stale = w.next_markdown_update(due).0.unwrap().run();
    keys(&mut w, " **two**");
    w.finish_markdown_update(stale);
    assert_eq!(w.pane_content(reader).unwrap().0.line(0), "Paragraph 1");
    let due = w.next_markdown_update(due).1.unwrap();
    let fresh = w.next_markdown_update(due).0.unwrap().run();
    w.finish_markdown_update(fresh);
    w.handle(Input::Escape);
    keys(&mut w, "G");
    w.layout_panes(110, 15);
    let (doc, view) = w.pane_content(reader).unwrap();
    assert_eq!(doc.line(0), "Paragraph 1 draft two");
    assert_eq!(doc.line_of(view.cursor), 20);
    assert_eq!(view.top_line, top);
    assert!(w.next_markdown_update(due).1.is_none());
    assert!(!std::fs::read_to_string(path).unwrap().contains("draft"));
}

#[test]
fn failed_live_projection_keeps_the_reader_until_a_new_revision_succeeds() {
    use std::time::Instant;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "# Original").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(110, 15);
    keys(&mut w, ":vsplit\n");
    open(&mut w, "gm");
    let reader = w.active_pane();
    w.handle(Input::Control('w'));
    keys(&mut w, "hA");
    w.handle(Input::Paste("x".repeat(512 * 1024)));
    w.handle(Input::Escape);
    let due = w.next_markdown_update(Instant::now()).1.unwrap();
    let failed = w.next_markdown_update(due).0.unwrap().run();
    w.finish_markdown_update(failed);
    assert!(w.message.contains("out of date"));
    assert_eq!(w.pane_content(reader).unwrap().0.line(0), "Original");
    let (retry, deadline) = w.next_markdown_update(due);
    assert!(retry.is_none() && deadline.is_none());

    keys(&mut w, "uA fixed");
    w.handle(Input::Escape);
    let due = w.next_markdown_update(due).1.unwrap();
    let fresh = w.next_markdown_update(due).0.unwrap().run();
    w.handle(Input::Control('w'));
    keys(&mut w, "l");
    w.finish_markdown_update(fresh);
    assert_eq!(w.active_pane(), reader);
    assert_eq!(w.document.line(0), "Original fixed");
}

#[test]
fn a_sibling_edit_translates_both_parked_source_anchors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    long_markdown(&path);
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(110, 21);
    keys(&mut w, ":vsplit\n47G4lzz");
    let right = w.active_pane();
    let top = w.pane_content(right).unwrap().1.top_line;
    open(&mut w, "gm");
    w.handle(Input::Control('w'));
    keys(&mut w, "hggiFirst line\nSecond line\n");
    w.handle(Input::Escape);
    w.handle(Input::Control('w'));
    keys(&mut w, "lgm");
    assert_eq!((w.cursor_line(), w.cursor_column()), (48, 4));
    assert_eq!(w.pane_content(right).unwrap().1.top_line, top + 2);
}

#[test]
fn closing_a_reader_forgets_its_position_only_in_that_tab() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    long_markdown(&path);
    let mut w = Workspace::open(&path).unwrap();
    open(&mut w, "gm");
    let reader = w.active_document_id();
    keys(&mut w, "19G");
    open(&mut w, &format!(":tabnew {}\n", path.display()));
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), reader);
    keys(&mut w, "25Ggt:bd\n");
    assert_eq!(w.document.path(), Some(path.as_path()));
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), reader);
    assert_eq!(w.cursor_line(), 0);
    keys(&mut w, "gt");
    assert_eq!(w.active_document_id(), reader);
    assert_eq!(w.cursor_line(), 24);
}

#[test]
fn standalone_images_are_selectable_and_copy_png_not_alt_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(12, 8, image::Rgb([4, 82, 190]))
        .save(dir.path().join("sample pic.png"))
        .unwrap();
    std::fs::write(&path, "Intro\n\n![Visible photo](sample%20pic.png)\n\nCaption\n\n![Remote](https://example.invalid/sample.png)").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(64, 20);
    open(&mut w, "gm");
    keys(&mut w, "]i");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 0));
    let Some(Effect::ImageClipboard(png)) = keys(&mut w, "vy") else {
        panic!("expected PNG clipboard effect: {}", w.message)
    };
    let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .unwrap()
        .into_rgb8();
    assert_eq!(decoded.get_pixel(1, 1).0, [4, 82, 190]);
    w.finish_clipboard(Ok(None));
    keys(&mut w, "]i");
    assert_eq!(w.cursor_line(), 3);
    assert!(keys(&mut w, "vy").is_none());
    assert_eq!(w.message, "Image is unavailable to copy");
    keys(&mut w, "[i");
    assert_eq!(w.cursor_line(), 1);
    let Some(Effect::Clipboard { copy: Some(text) }) = keys(&mut w, "ggV2jy") else {
        panic!("expected mixed text clipboard: {}", w.message)
    };
    assert_eq!(text, "Intro\nCaption\n");
    assert_eq!(w.message, "Copied text only; images skipped");
}

#[test]
fn common_jpeg_dimensions_copy_and_mixed_selection_preserves_literal_space() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(1920, 1080, image::Rgb([4, 82, 190]))
        .save(dir.path().join("sample.jpg"))
        .unwrap();
    std::fs::write(&path, "![Photo](sample.jpg)\n\n     X").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(64, 20);
    open(&mut w, "gm");
    let Some(Effect::ImageClipboard(png)) = keys(&mut w, "vy") else {
        panic!("expected full-resolution PNG: {}", w.message)
    };
    assert_eq!(
        image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .unwrap()
            .into_rgb8()
            .dimensions(),
        (1920, 1080)
    );
    w.finish_clipboard(Ok(None));
    let Some(Effect::Clipboard { copy: Some(text) }) = keys(&mut w, "ggvjy") else {
        panic!("expected text clipboard: {}", w.message)
    };
    assert_eq!(text, " ");
    assert_eq!(w.message, "Copied text only; images skipped");
}

#[test]
fn mixed_image_copy_preserves_an_empty_code_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(12, 8, image::Rgb([4, 82, 190]))
        .save(dir.path().join("photo.png"))
        .unwrap();
    std::fs::write(&path, "![Test](photo.png)\n\n```\n\nhello\n```").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    open(&mut w, "gm");
    for (command, expected) in [("ggVjy", "\n"), ("ggV2jy", "\nhello")] {
        let Some(Effect::Clipboard { copy: Some(text) }) = keys(&mut w, command) else {
            panic!("expected text clipboard: {}", w.message)
        };
        assert_eq!(text, expected);
        assert_eq!(w.message, "Copied text only; images skipped");
        w.finish_clipboard(Ok(None));
    }
}

#[test]
fn canceled_or_failed_render_never_replaces_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, "# Heading").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let source = w.active_document_id();
    let Some(Effect::Open(request)) = keys(&mut w, "gm") else {
        panic!("expected render")
    };
    w.handle(Input::Escape);
    w.finish_open(request.read(None));
    assert_eq!(w.active_document_id(), source);
    keys(&mut w, "i");
    w.handle(Input::Paste("a".repeat(512 * 1024 + 1)));
    w.handle(Input::Escape);
    open(&mut w, "gm");
    assert_eq!(w.active_document_id(), source);
    assert!(w.message.contains("exceeds 512 KiB"), "{}", w.message);
}
