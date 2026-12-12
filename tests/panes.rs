use den::{
    document::Document,
    editing::{Command, Input},
    terminal_ui,
    workspace::{Effect, OpenDocument, Workspace},
};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
};
use std::{fs, path::Path};

fn keys(w: &mut Workspace, keys: &str) -> Option<Effect> {
    let mut effect = None;
    for ch in keys.chars() {
        let input = match ch {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x17' => Input::Control('w'),
            _ => Input::Char(ch),
        };
        if let Some(next) = w.handle(input) {
            assert!(effect.is_none());
            effect = Some(next);
        }
    }
    effect
}

fn request(w: &mut Workspace, command: &str, path: &Path) -> OpenDocument {
    let Some(Effect::Open(request)) = keys(w, &format!(":{command} {}\n", path.display())) else {
        panic!("expected open request: {}", w.message)
    };
    request
}

fn open(w: &mut Workspace, command: &str, path: &Path) {
    let request = request(w, command, path);
    w.finish_open(request.read(None));
}

fn text(w: &Workspace) -> String {
    w.document.snapshot().to_string()
}

#[test]
fn hidden_close_choices_and_unadvertised_aliases_cannot_discard() {
    let mut w = Workspace::new(Document::from_text("draft"));
    keys(&mut w, "i!\x1b:bd\n");
    let mut terminal = Terminal::new(TestBackend::new(23, 3)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    keys(&mut w, "dn");
    assert!(w.confirming_buffer_close());
    assert_eq!(text(&w), "!draft");
    terminal.backend_mut().resize(23, 5);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let frame: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(frame.contains("Esc Cancel") && frame.contains("d Discard"));
    keys(&mut w, "nyS");
    assert!(w.confirming_buffer_close());
    assert!(keys(&mut w, "s").is_none());
    assert!(!w.confirming_buffer_close());
    assert_eq!(w.prompt().unwrap().text, "w ");
    keys(&mut w, "\x1b\x1b");
    assert_eq!(text(&w), "!draft");
}

#[test]
fn alternate_and_buffer_close_restore_the_window_local_caret() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("a.txt");
    let target = dir.path().join("b.txt");
    fs::write(&origin, "line\n".repeat(50)).unwrap();
    fs::write(&target, "other\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    w.layout_panes(80, 20);
    keys(&mut w, "4G:vs\n32Gzz");
    let top = w.view.top_line;
    open(&mut w, "e", &target);
    w.handle(Input::Control('6'));
    assert_eq!((w.cursor_line(), w.view.top_line), (31, top));
    w.handle(Input::Control('6'));
    keys(&mut w, ":bd\n");
    assert_eq!((w.cursor_line(), w.view.top_line), (31, top));
    keys(&mut w, "\x17h");
    assert_eq!(w.cursor_line(), 3);
}

#[test]
fn split_preflight_counts_the_new_buffer_row() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    let other = dir.path().join("other.txt");
    fs::write(&file, "origin\n").unwrap();
    fs::write(&other, "other\n").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    w.layout_panes(65, 3);
    keys(&mut w, ":new\n");
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.message, "Not enough room for another pane");
    open(&mut w, "sp", &other);
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.document.path(), Some(file.as_path()));
    w.layout_panes(65, 4);
    open(&mut w, "sp", &other);
    assert_eq!(w.pane_count(), 2);
}

#[test]
fn directional_focus_uses_the_screen_row_of_a_wrapped_caret() {
    let dir = tempfile::tempdir().unwrap();
    let long = dir.path().join("long.md");
    let upper = dir.path().join("upper.txt");
    let lower = dir.path().join("lower.txt");
    fs::write(&long, "abcdefghijklmnopqrstuvwxyz".repeat(30)).unwrap();
    fs::write(&upper, "upper\n").unwrap();
    fs::write(&lower, "lower\n").unwrap();
    let mut w = Workspace::open(&long).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    open(&mut w, "vs", &upper);
    open(&mut w, "sp", &lower);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    keys(&mut w, "\x17h690l\x17l");
    assert_eq!(w.document.path(), Some(lower.as_path()));
}

#[test]
fn opening_a_file_retires_the_empty_startup_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    fs::write(&file, "file\n").unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    let scratch = w.active_document_id();
    open(&mut w, "e", &file);
    assert_ne!(w.active_document_id(), scratch);
    keys(&mut w, "]b[b");
    w.handle(Input::Control('6'));
    assert_eq!(w.document.path(), Some(file.as_path()));
    keys(&mut w, "s ");
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let frame: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(frame.contains("Buffers") && !frame.contains("No Name"));
}

#[test]
fn pending_or_visible_startup_scratch_and_unrelated_tabs_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    fs::write(&file, "file\n").unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    let scratch = w.active_document_id();
    open(&mut w, "tabnew", &file);
    keys(&mut w, "gT");
    assert_eq!(w.active_document_id(), scratch);
    assert!(w.document.is_empty());

    open(&mut w, "vs", &file);
    keys(&mut w, "\x17h");
    assert_eq!(w.active_document_id(), scratch);
    keys(&mut w, "iunsaved\x1b");
    open(&mut w, "e", &file);
    w.handle(Input::Control('6'));
    assert_eq!(w.active_document_id(), scratch);
    assert_eq!(text(&w), "unsaved");
}

#[test]
fn close_buffer_replaces_each_window_with_its_own_alternate() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    let c = dir.path().join("c.txt");
    for (path, contents) in [(&a, "a"), (&b, "b"), (&c, "c")] {
        fs::write(path, contents).unwrap();
    }
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "\x1b");
    let left = w.active_pane();
    open(&mut w, "vs", &b);
    let right = w.active_pane();
    open(&mut w, "e", &c);
    keys(&mut w, "\x17h");
    open(&mut w, "e", &c);
    let layout = w.layout_panes(80, 20);
    keys(&mut w, " bd");
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.layout_panes(80, 20), layout);
    assert_eq!(w.pane_content(left).unwrap().0.path(), Some(a.as_path()));
    assert_eq!(w.pane_content(right).unwrap().0.path(), Some(b.as_path()));
    keys(&mut w, "s ");
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let frame = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(frame.contains("Buffers") && !frame.contains("c.txt"));
}

#[test]
fn buffer_switches_stay_in_the_focused_window_and_keep_its_own_alternate() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    let c = dir.path().join("c.txt");
    for path in [&a, &b, &c] {
        fs::write(path, "text").unwrap();
    }
    let mut w = Workspace::open(&a).unwrap();
    let left = w.active_pane();
    open(&mut w, "vs", &b);
    let right = w.active_pane();
    open(&mut w, "e", &c);
    let layout = w.layout_panes(80, 20);

    keys(&mut w, "\x17h]b");
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.document.path(), Some(b.as_path()));
    w.handle(Input::Control('^'));
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.document.path(), Some(a.as_path()));
    assert_eq!(w.pane_content(right).unwrap().0.path(), Some(c.as_path()));

    keys(&mut w, "\x17l");
    w.handle(Input::Control('6'));
    assert_eq!(w.active_pane(), right);
    assert_eq!(w.document.path(), Some(b.as_path()));
    keys(&mut w, "2]b");
    assert_eq!(w.document.path(), Some(a.as_path()));
    keys(&mut w, "[b");
    assert_eq!(w.document.path(), Some(c.as_path()));
    assert_eq!(w.pane_content(left).unwrap().0.path(), Some(a.as_path()));
    assert_eq!(w.layout_panes(80, 20), layout);
}

#[test]
fn buffer_row_disambiguates_hidden_buffers_and_keeps_the_focused_label_visible() {
    use den::theme::Theme;
    use ratatui::style::Color;

    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("left/main.rs");
    let b = dir.path().join("right/main.rs");
    for path in [&a, &b] {
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(path, "source text\n").unwrap();
    }
    let mut w = Workspace::open(&a).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(48, 10)).unwrap();
    let row = |terminal: &Terminal<TestBackend>, y| {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
    };
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(row(&terminal, 0).contains("source text"));
    open(&mut w, "e", &b);
    keys(&mut w, "ix\x1b");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(row(&terminal, 0).starts_with(" left/main.rs  right/main.rs + "));
    assert!(row(&terminal, 1).contains("xsource text"));
    let frame = terminal.backend().buffer();
    assert_eq!(frame[(1, 0)].fg, Color::from(Theme::MACCHIATO.picker_muted));
    assert_eq!(frame[(15, 0)].fg, Color::from(Theme::MACCHIATO.foreground));

    let mut narrow = Terminal::new(TestBackend::new(17, 10)).unwrap();
    narrow.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(row(&narrow, 0).contains("right/main.rs"));
    assert!(!row(&narrow, 0).contains("left"));

    keys(&mut w, ":bd!\n");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(row(&terminal, 0).contains("source text"));
}

#[test]
fn closing_dirty_buffer_can_cancel_discard_or_save_and_keeps_the_last_window() {
    for choice in ['\x1b', 'd', 's'] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "a").unwrap();
        let mut w = Workspace::open(&path).unwrap();
        keys(&mut w, "\x1bir\x1b:bd\n");
        assert!(w.confirming_buffer_close());
        let effect = keys(&mut w, &choice.to_string());
        assert!(!w.confirming_buffer_close());
        if choice == 's' {
            let Some(Effect::Save {
                request,
                quit_after,
            }) = effect
            else {
                panic!("expected save")
            };
            assert_eq!(w.document.path(), Some(path.as_path()));
            w.finish_pane_save(
                w.active_document_id(),
                w.active_pane(),
                request.write(),
                quit_after,
            );
        }
        assert_eq!(w.layout_panes(80, 20).len(), 1);
        assert_eq!(text(&w), if choice == '\x1b' { "ra" } else { "" });
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            if choice == 's' { "ra" } else { "a" }
        );
    }
}

#[test]
fn save_and_close_cannot_replace_the_input_owner_of_a_pending_open() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.txt");
    let neighbor = dir.path().join("neighbor.txt");
    let target = dir.path().join("target.txt");
    fs::write(&origin, "keep origin\n").unwrap();
    fs::write(&neighbor, "keep neighbor\n").unwrap();
    fs::write(&target, "open target\n").unwrap();
    let mut w = Workspace::open(&neighbor).unwrap();
    open(&mut w, "e", &origin);
    let pane = w.active_pane();
    let id = w.active_document_id();
    let Some(Effect::Save { request: save, .. }) = keys(&mut w, "i!\x1b:bd\ns") else {
        panic!("expected save");
    };
    let opening = request(&mut w, "e", &target);
    w.guard_command_open();
    w.finish_pane_save(id, pane, save.write(), false);
    assert!(w.command_opening());
    assert_eq!(w.document.path(), Some(origin.as_path()));
    keys(&mut w, "0ddQ");
    assert!(!w.should_quit);
    assert_eq!(text(&w), "!keep origin\n");
    w.finish_open(opening.read(None));
    assert_eq!(w.document.path(), Some(target.as_path()));
    assert_eq!(text(&w), "open target\n");
    assert_eq!(fs::read_to_string(neighbor).unwrap(), "keep neighbor\n");
}

#[test]
fn overlapping_save_and_close_requests_keep_both_intents() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    let left = w.active_pane();
    let first = w.active_document_id();
    open(&mut w, "vs", &b);
    let right = w.active_pane();
    let second = w.active_document_id();
    keys(&mut w, "i!\x1b\x17h");
    let Some(Effect::Save {
        request: save_a, ..
    }) = keys(&mut w, "i!\x1b:bd\ns")
    else {
        panic!("expected first save");
    };
    keys(&mut w, "\x17l");
    let Some(Effect::Save {
        request: save_b, ..
    }) = keys(&mut w, ":bd\ns")
    else {
        panic!("expected second save");
    };
    w.finish_pane_save(second, right, save_b.write(), false);
    keys(&mut w, "\x17h");
    w.finish_pane_save(first, left, save_a.write(), false);
    assert!(w.document.path().is_none());
    assert_eq!(fs::read_to_string(a).unwrap(), "!a");
    assert_eq!(fs::read_to_string(b).unwrap(), "!b");
}

#[test]
fn save_and_close_keeps_newer_edits_and_refuses_external_conflicts() {
    for conflict in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "a").unwrap();
        let mut w = Workspace::open(&path).unwrap();
        let Some(Effect::Save {
            request,
            quit_after,
        }) = keys(&mut w, "\x1bir\x1b bds")
        else {
            panic!("expected save");
        };
        if conflict {
            fs::write(&path, "external").unwrap();
        } else {
            keys(&mut w, "ix\x1b");
        }
        w.finish_pane_save(
            w.active_document_id(),
            w.active_pane(),
            request.write(),
            quit_after,
        );
        assert_eq!(w.document.path(), Some(path.as_path()));
        assert!(w.document.is_dirty());
        assert_eq!(text(&w), if conflict { "ra" } else { "xra" });
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            if conflict { "external" } else { "ra" }
        );
    }
}

#[test]
fn jumplist_can_reopen_a_clean_closed_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "\x1b");
    open(&mut w, "e", &b);
    open(&mut w, "e", &a);
    keys(&mut w, " bd");
    let Some(Effect::Open(jump)) = w.handle(Input::Control('o')) else {
        panic!("expected jump to closed file")
    };
    w.finish_open(jump.read(None));
    assert_eq!(w.document.path(), Some(a.as_path()));
}

#[test]
fn reopening_a_closed_rust_buffer_has_a_new_revision_and_loads_disk_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.rs");
    fs::write(&path, "fn old() {}\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "\x1bi// unsaved \x1b");
    let prior = w.document.revision();
    keys(&mut w, ":bd!\n");
    open(&mut w, "e", &path);
    assert_eq!(text(&w), "fn old() {}\n");
    assert!(w.document.revision() > prior);
}

#[test]
fn opening_a_file_is_silent_but_read_errors_still_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    fs::write(&path, "contents").unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    keys(&mut w, "\x1b");

    let pending = request(&mut w, "e", &path);
    assert!(w.message.is_empty(), "{}", w.message);
    w.finish_open(pending.read(None));
    assert_eq!(text(&w), "contents");
    assert!(w.message.is_empty(), "{}", w.message);

    let invalid = dir.path().join("invalid.txt");
    fs::write(&invalid, [0xff]).unwrap();
    open(&mut w, "e", &invalid);
    assert!(w.message.starts_with("Cannot open document:"));
    assert_eq!(text(&w), "contents");
}

#[test]
fn screen_line_motions_respect_context_but_operator_targets_use_visible_rows() {
    let original = (1..=30).map(|n| format!("  {n}\n")).collect::<String>();
    let mut w = Workspace::new(Document::from_text(&original));
    w.layout_panes(40, 12);
    keys(&mut w, "15Gzz");
    let top = w.view.top_line;
    keys(&mut w, "H");
    assert_eq!((w.cursor_line(), w.cursor_column()), (top + 4, 2));
    keys(&mut w, "M");
    assert_eq!(w.cursor_line(), top + 5);
    keys(&mut w, "L");
    assert_eq!(w.cursor_line(), top + 7);
    keys(&mut w, "dH");
    assert_eq!(w.document.line_count(), 23);
    assert_eq!(w.document.line(top), format!("  {}", top + 9));
    keys(&mut w, "u");
    assert_eq!(text(&w), original);
}

#[test]
fn nested_splits_focus_cycle_resize_move_to_edges_and_survive_tiny_terminal() {
    let mut w = Workspace::new(Document::from_text("one\ntwo\n"));
    let first = w.active_pane();
    keys(&mut w, ":vs\n");
    let right = w.active_pane();
    keys(&mut w, "\x17s");
    let bottom = w.active_pane();
    let areas = w.layout_panes(81, 20);
    assert_eq!(
        areas
            .iter()
            .map(|(id, a)| (*id, a.x, a.y, a.width, a.height))
            .collect::<Vec<_>>(),
        vec![
            (first, 0, 0, 40, 20),
            (right, 41, 0, 40, 10),
            (bottom, 41, 11, 40, 9)
        ]
    );
    keys(&mut w, "\x17k\x17h");
    assert_eq!(w.active_pane(), first);
    keys(&mut w, "\x17p");
    assert_eq!(w.active_pane(), right);
    keys(&mut w, "\x17w");
    assert_eq!(w.active_pane(), bottom);
    keys(&mut w, "\x17W\x171w");
    assert_eq!(w.active_pane(), first);
    keys(&mut w, "\x17b\x173+");
    assert_eq!(w.layout_panes(81, 20)[2].1.height, 12);
    keys(&mut w, "\x17=");
    assert_eq!(w.layout_panes(81, 20)[2].1.height, 9);
    keys(&mut w, "\x17K");
    let layout = w.layout_panes(81, 20);
    assert_eq!(layout[0].0, bottom);
    assert_eq!(layout[0].1.width, 81);
    assert_eq!(layout[0].1.y, 0);
    assert_eq!(w.layout_panes(2, 1).len(), 1);
    keys(&mut w, "\x17w");
    assert_eq!(w.active_pane(), first);
    assert_eq!(w.layout_panes(81, 20).len(), 3);
    keys(&mut w, ":only\n:close\n");
    assert_eq!(w.pane_count(), 1);
    assert!(!w.should_quit);
    assert!(w.message.contains("last pane"));
}

#[test]
fn shared_document_maps_other_cursors_and_uses_one_undo_history() {
    let original = "alpha\r\ne\u{301} 👩‍💻 tail\r\nlast";
    let mut w = Workspace::new(Document::from_text(original));
    let left = w.active_pane();
    keys(&mut w, "j0w");
    let anchor = w.view.cursor;
    w.view.top_line = 1;
    keys(&mut w, ":vsplit\nggi!\x1b");
    let right = w.active_pane();
    assert_eq!(text(&w), format!("!{original}"));
    assert_eq!(w.pane_content(left).unwrap().1.cursor, anchor + 1);
    assert_eq!(w.pane_content(left).unwrap().1.top_line, 1);
    assert_eq!(w.pane_content(right).unwrap().1.cursor, 0);
    keys(&mut w, "\x17hu");
    assert_eq!(text(&w), original);
    assert_eq!(w.pane_content(right).unwrap().1.cursor, 0);
    w.handle(Input::Control('r'));
    assert_eq!(text(&w), format!("!{original}"));
    assert_eq!(w.document.history_len(), 2);
    keys(&mut w, ":q\n");
    assert_eq!(w.active_pane(), right);
    assert!(!w.should_quit);
    assert!(w.document.is_dirty());
}

#[test]
fn quit_shortcuts_close_only_the_focused_split_and_keep_its_dirty_buffer() {
    for quit in ["Q", "ZQ", ":quit\n"] {
        let mut w = Workspace::new(Document::from_text("left"));
        let left = w.active_pane();
        keys(&mut w, ":vnew\niunsaved\x1b");
        assert_eq!(w.pane_count(), 2);
        let right = w.active_pane();
        keys(&mut w, "Z\x1b");
        assert_eq!(w.active_pane(), right);
        keys(&mut w, quit);
        assert_eq!(w.pane_count(), 1, "{quit:?}");
        assert_eq!(w.active_pane(), left);
        assert!(!w.should_quit);
        keys(&mut w, ":quit\n");
        assert!(!w.should_quit, "the hidden draft must still block exit");
        assert!(w.confirming_buffer_close());
        keys(&mut w, "\n");
        assert_eq!(text(&w), "unsaved");
        assert!(w.document.is_dirty());
        keys(&mut w, quit);
        assert_eq!(w.should_quit, quit == "ZQ");
        assert_eq!(w.confirming_buffer_close(), quit != "ZQ");
    }
}

#[test]
fn a_closed_panes_document_stays_loaded_and_dirty_documents_block_exit() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("first.txt");
    let b = dir.path().join("second with spaces.txt");
    fs::write(&a, "first").unwrap();
    fs::write(&b, "second").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    open(&mut w, "vs", &b);
    assert_eq!(text(&w), "second");
    keys(&mut w, "i!\x1b:close\n:qa\n");
    assert!(!w.should_quit);
    assert!(w.confirming_buffer_close());
    keys(&mut w, "\x1b");
    assert_eq!(text(&w), "first");
    fs::write(&b, [255]).unwrap();
    open(&mut w, "sp", &b);
    assert_eq!(text(&w), "!second");
    assert!(w.document.is_dirty());
    keys(&mut w, ":only\n:bp\n");
    assert_eq!(text(&w), "first");
    assert_eq!(w.pane_count(), 1);
    keys(&mut w, ":bn\n");
    assert_eq!(text(&w), "!second");
    keys(&mut w, ":qa!\n");
    assert!(w.should_quit);
}

#[test]
fn asynchronous_saves_and_reloads_are_routed_to_the_originating_document() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    let left = w.active_pane();
    open(&mut w, "vs", &b);
    let right = w.active_pane();
    let right_document = w.active_document_id();
    let Some(Effect::Save {
        request,
        quit_after,
    }) = keys(&mut w, "i!\x1b:wq\n")
    else {
        panic!("expected save")
    };
    keys(&mut w, "\x17h");
    w.finish_pane_save(right_document, right, request.write(), quit_after);
    assert_eq!(fs::read_to_string(&b).unwrap(), "!b");
    assert_eq!(text(&w), "a");
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.pane_count(), 1);
    assert!(!w.should_quit);
    let (left_document, check) = w.next_file_check(Some(right_document)).unwrap();
    assert_eq!(left_document, w.active_document_id());
    fs::write(&a, "reloaded").unwrap();
    let observation = check.read();
    open(&mut w, "vs", &b);
    w.finish_pane_file_check(left_document, observation);
    assert_eq!(text(&w), "!b");
    let (doc, _) = w.pane_content(left).unwrap();
    assert_eq!(doc.snapshot().to_string(), "reloaded");
}

#[test]
fn background_save_and_quit_keeps_newer_edits_and_both_tab_carets() {
    for conflict in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("shared.txt");
        let other = dir.path().join("other.txt");
        fs::write(&shared, "alpha\nbravo\ncharlie\n").unwrap();
        fs::write(&other, "stay\nput\n").unwrap();
        let mut w = Workspace::open(&shared).unwrap();
        let origin = w.active_pane();
        let target = w.active_document_id();
        let Some(Effect::Save {
            request,
            quit_after,
        }) = keys(&mut w, "j2li!\x1b:wq\n")
        else {
            panic!("expected a save-and-quit request: {}", w.message);
        };
        open(&mut w, "tabnew", &shared);
        assert!(keys(&mut w, "ggli?\x1b:w\n").is_none());
        assert!(w.message.contains("already in progress"), "{}", w.message);
        open(&mut w, "e", &other);
        keys(&mut w, "jli#\x1b");

        let expected_disk: &[u8] = if conflict {
            let external = b"external\nbravo\ncharlie\n";
            fs::write(&shared, external).unwrap();
            external
        } else {
            b"alpha\nbr!avo\ncharlie\n"
        };
        let result = request.write();
        assert_eq!(result.is_err(), conflict);
        w.finish_pane_save(target, origin, result, quit_after);
        assert!(!w.should_quit);
        assert_eq!(w.tab_count(), 2);
        assert_eq!(w.document.path(), Some(other.as_path()));
        assert_eq!(text(&w), "stay\np#ut\n");
        assert!(w.document.is_dirty());
        assert_eq!((w.cursor_line(), w.cursor_column()), (1, 1));
        assert_eq!(fs::read(&other).unwrap(), b"stay\nput\n");
        assert_eq!(fs::read(&shared).unwrap(), expected_disk);

        w.handle(Input::Control('6'));
        assert_eq!(w.document.path(), Some(shared.as_path()));
        assert_eq!((w.cursor_line(), w.cursor_column()), (0, 1));
        assert_eq!(text(&w), "a?lpha\nbr!avo\ncharlie\n");
        assert!(w.document.is_dirty());
        keys(&mut w, "gT");
        assert_eq!(w.active_pane(), origin);
        assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
        assert_eq!(text(&w), "a?lpha\nbr!avo\ncharlie\n");
        assert!(w.document.is_dirty());

        if conflict {
            let Some(Effect::Reload(compare)) = keys(&mut w, ":compare\n") else {
                panic!("expected to be able to review the conflict: {}", w.message);
            };
            w.finish_reload(compare.read());
            keys(&mut w, "m\n");
        }
        let Some(Effect::Save {
            request,
            quit_after,
        }) = keys(&mut w, ":w\n")
        else {
            panic!("expected a retry for the originating buffer: {}", w.message);
        };
        w.finish_pane_save(target, origin, Ok(request.write().unwrap()), quit_after);
        assert!(!w.should_quit);
        assert_eq!(w.tab_count(), 2);
        assert_eq!(w.active_pane(), origin);
        assert!(!w.document.is_dirty());
        assert_eq!(fs::read(&shared).unwrap(), b"a?lpha\nbr!avo\ncharlie\n");
        assert_eq!(fs::read(&other).unwrap(), b"stay\nput\n");
    }
}

#[test]
fn search_clipboard_and_open_results_cannot_jump_into_another_pane() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("other");
    fs::write(&path, "other").unwrap();
    let mut w = Workspace::new(Document::from_text("first second"));
    keys(&mut w, ":vs\n");
    let right = w.active_pane();
    let promised_open = request(&mut w, "sp", &path);
    w.execute(Command::PasteClipboard);
    keys(&mut w, "\x17h");
    w.finish_clipboard(Ok(Some("wrong pane".into())));
    w.finish_open(promised_open.read(None));
    keys(&mut w, "\x17l");
    let Some(Effect::Search(search)) = w.execute(Command::Search {
        pattern: "second".into(),
        backward: false,
        count: 1,
    }) else {
        panic!("expected search")
    };
    keys(&mut w, "\x17h");
    assert_eq!(
        w.active_pane(),
        right,
        "pending foreground search owns input"
    );
    keys(&mut w, "\x1b\x17h");
    assert_ne!(w.active_pane(), right);
    w.finish_search(den::workspace::SearchWorker::default().run(search));
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.view.cursor, 0);
    assert_eq!(text(&w), "first second");
    assert_eq!(w.pane_content(right).unwrap().1.cursor, 0);
}

#[test]
fn splitting_a_symlink_to_an_open_path_shares_the_unsaved_document() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("target");
    let link = dir.path().join("link");
    fs::write(&path, "original").unwrap();
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let id = w.active_document_id();
    keys(&mut w, "i!\x1b");
    open(&mut w, "vs", &link);
    assert_eq!(w.active_document_id(), id);
    assert_eq!(text(&w), "!original");
    keys(&mut w, "u\x17h");
    assert_eq!(text(&w), "original");
    assert!(!w.document.is_dirty());
}

#[test]
fn frontend_paints_both_documents_and_the_focused_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("right.txt");
    fs::write(&path, "right").unwrap();
    let mut w = Workspace::new(Document::from_text("left"));
    let mut terminal = Terminal::new(TestBackend::new(41, 8)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    open(&mut w, "vs", &path);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    assert_eq!((cursor.x, cursor.y), (23, 1));
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(2, 1)].symbol(), "l");
    assert_eq!(buffer[(20, 1)].symbol(), "│");
    assert_eq!(buffer[(23, 1)].symbol(), "r");
}

#[test]
fn cursor_motions_keep_four_rows_of_context_until_document_edges() {
    let original = ["line"; 40].join("\n");
    let mut w = Workspace::new(Document::from_text(&original));
    let mut terminal = Terminal::new(TestBackend::new(40, 13)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    // These cursor rows and viewport positions also occur in a 12-row
    // Neovim window with nowrap and scrolloff=4.
    for (motion, line, top) in [
        ("7j", 7, 0),
        ("j", 8, 1),
        ("j", 9, 2),
        ("j", 10, 3),
        ("k", 9, 3),
        ("4k", 5, 1),
        ("k", 4, 0),
        ("G", 39, 28),
        ("k", 38, 28),
        ("gg", 0, 0),
    ] {
        keys(&mut w, motion);
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        assert_eq!((w.cursor_line(), w.view.top_line), (line, top), "{motion}");
        assert_eq!(
            usize::from(terminal.backend_mut().get_cursor_position().unwrap().y),
            line - top
        );
    }
    keys(&mut w, "v8j");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert_eq!((w.view.top_line, w.view.selection.unwrap().anchor), (1, 0));
    assert_eq!(text(&w), original);
}

#[test]
fn z_commands_position_the_cursor_line_using_the_focused_panes_height() {
    let original = "  ab界cd\r\n".repeat(50);
    let mut w = Workspace::new(Document::from_text(&original));
    let above = w.active_pane();
    let mut terminal = Terminal::new(TestBackend::new(40, 26)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    keys(&mut w, "20gg4lzt:split\n");
    assert_eq!(w.cursor_line(), 19);
    let column = w.cursor_column();
    for (keys_to_send, expected_y, expected_top) in [("zt", 17, 15), ("zz", 18, 14), ("zb", 20, 12)]
    {
        keys(&mut w, keys_to_send);
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        assert_eq!(
            terminal.backend_mut().get_cursor_position().unwrap().y,
            expected_y
        );
        assert_eq!(w.view.top_line, expected_top);
        assert_eq!(w.cursor_line(), 19);
        assert_eq!(w.cursor_column(), column);
        assert_eq!(w.pane_content(above).unwrap().1.top_line, 15);
    }
    assert_eq!(text(&w), original);
    assert_eq!(w.document.history_len(), 1);
}

#[test]
fn half_page_scroll_moves_the_cursor_and_only_the_focused_pane() {
    let original = "  ab界cd\r\n".repeat(50);
    let mut w = Workspace::new(Document::from_text(&original));
    let above = w.active_pane();
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    keys(&mut w, "20gg4lzt:split\n");
    let column = w.cursor_column();

    w.handle(Input::Control('d'));
    assert_eq!((w.cursor_line(), w.view.top_line), (23, 19)); // Half of 9 rows; `zt` already kept context.
    keys(&mut w, "2");
    w.handle(Input::Control('d'));
    assert_eq!((w.cursor_line(), w.view.top_line), (25, 21));
    keys(&mut w, "v");
    let anchor = w.view.cursor;
    w.handle(Input::Control('u'));
    assert_eq!((w.cursor_line(), w.view.top_line), (23, 19)); // Reuses the count of two.
    assert_eq!(w.view.selection.unwrap().anchor, anchor);
    assert_eq!(w.cursor_column(), column);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert_eq!(terminal.backend_mut().get_cursor_position().unwrap().y, 14);
    assert_eq!(w.pane_content(above).unwrap().1.top_line, 15);
    assert_eq!(text(&w), original);
    assert_eq!(w.document.history_len(), 1);
}

#[test]
fn half_page_scroll_clamps_at_document_edges_and_handles_one_row() {
    let mut w = Workspace::new(Document::from_text(&"line\n".repeat(10)));
    w.layout_panes(40, 6);
    keys(&mut w, "8ggzt");
    w.handle(Input::Control('d'));
    assert_eq!((w.cursor_line(), w.view.top_line), (10, 5));
    w.handle(Input::Control('d'));
    assert_eq!((w.cursor_line(), w.view.top_line), (10, 5));
    keys(&mut w, "9999");
    w.handle(Input::Control('u'));
    assert_eq!((w.cursor_line(), w.view.top_line), (2, 0)); // Count is capped, then cursor context applies.
    w.handle(Input::Control('u'));
    assert_eq!((w.cursor_line(), w.view.top_line), (0, 0));
    w.layout_panes(40, 1);
    w.handle(Input::Control('d'));
    assert_eq!((w.cursor_line(), w.view.top_line), (1, 1));
}

#[test]
fn screen_motions_and_paging_follow_the_caret_without_intervening_paint() {
    let text = "line\n".repeat(40);
    for (input, line, top) in [
        (Input::Char('H'), 18, 14),
        (Input::Char('M'), 18, 14),
        (Input::Char('L'), 19, 14),
        (Input::Control('d'), 24, 19),
    ] {
        let mut w = Workspace::new(Document::from_text(&text));
        w.layout_panes(40, 10);
        keys(&mut w, "20gg");
        w.handle(input.clone());
        assert_eq!((w.cursor_line(), w.view.top_line), (line, top), "{input:?}");
    }
}

#[test]
fn paging_matches_neovim_on_ten_unwrapped_rows() {
    let mut w = Workspace::new(Document::from_text(&"  ab界cd\n".repeat(39)));
    w.layout_panes(40, 10);
    keys(&mut w, "4l");
    let column = w.cursor_column();
    // Tested against Neovim with nowrap, nostartofline and scrolloff=4.
    for (key, top, line) in [('f', 8, 12), ('f', 16, 20), ('b', 8, 13), ('b', 0, 5)] {
        w.handle(Input::Control(key));
        assert_eq!(
            (w.view.top_line, w.cursor_line(), w.cursor_column()),
            (top, line, column)
        );
    }
    keys(&mut w, "gg");
    w.handle(Input::Control('d'));
    assert_eq!((w.view.top_line, w.cursor_line()), (5, 9));
    keys(&mut w, "2");
    w.handle(Input::Control('d'));
    assert_eq!((w.view.top_line, w.cursor_line()), (7, 11));
    w.handle(Input::Control('u'));
    assert_eq!((w.view.top_line, w.cursor_line()), (5, 9));
    w.layout_panes(40, 12);
    w.handle(Input::Control('d'));
    assert_eq!((w.view.top_line, w.cursor_line()), (11, 15)); // Resize resets the count.
}

#[test]
fn half_page_count_is_pane_local_even_when_both_show_the_same_document() {
    let mut w = Workspace::new(Document::from_text(&"line\n".repeat(40)));
    w.layout_panes(80, 10);
    let left = w.active_pane();
    keys(&mut w, "15gg:vsplit\n2");
    w.handle(Input::Control('d'));
    let right = w.active_pane();
    assert_eq!(w.view.top_line, 11); // Two rows from the viewport that followed `15gg`.
    w.handle(Input::Control('h'));
    assert_eq!(w.active_pane(), left);
    w.handle(Input::Control('d'));
    assert_eq!(w.view.top_line, 14); // Default is five in the other pane.
    w.handle(Input::Control('l'));
    assert_eq!(w.active_pane(), right);
    w.handle(Input::Control('d'));
    assert_eq!(w.view.top_line, 13); // The right pane still remembers two.
}

#[test]
fn full_pages_handle_counts_tiny_panes_and_eof_without_changing_text() {
    let original = "line\n".repeat(39);
    let mut w = Workspace::new(Document::from_text(&original));
    w.layout_panes(40, 10);
    keys(&mut w, "v");
    let anchor = w.view.selection.unwrap().anchor;
    keys(&mut w, "2");
    w.handle(Input::Control('f'));
    assert_eq!((w.view.top_line, w.cursor_line()), (16, 20));
    assert_eq!(w.view.selection.unwrap().anchor, anchor);
    keys(&mut w, "\x1b33gg");
    w.view.top_line = 27;
    for (key, top, line) in [('f', 35, 39), ('f', 39, 39), ('f', 39, 39), ('b', 29, 34)] {
        w.handle(Input::Control(key));
        assert_eq!((w.view.top_line, w.cursor_line()), (top, line));
    }
    for (height, step) in [(1, 1), (2, 2), (3, 3), (4, 3), (5, 3)] {
        w.layout_panes(40, height);
        keys(&mut w, "ggzt");
        w.handle(Input::Control('f'));
        assert_eq!(w.view.top_line, step);
        w.handle(Input::Control('b'));
        assert_eq!(w.view.top_line, 0);
    }
    assert_eq!(text(&w), original);
    assert_eq!(w.document.history_len(), 1);
}

#[test]
fn z_counts_preserve_display_column_and_aliases_move_to_first_nonblank() {
    let original = "  ab界cd\n".repeat(30);
    let mut w = Workspace::new(Document::from_text(&original));
    w.layout_panes(40, 8);
    keys(&mut w, "4l15zz");
    assert_eq!(
        (w.cursor_line(), w.cursor_column(), w.view.top_line),
        (14, 4, 11)
    );
    keys(&mut w, "z.");
    assert_eq!((w.cursor_column(), w.view.top_line), (2, 11));
    keys(&mut w, "10z\n");
    assert_eq!(
        (w.cursor_line(), w.cursor_column(), w.view.top_line),
        (9, 2, 6)
    );
    keys(&mut w, "vjzb");
    assert!(w.view.selection.is_some());
    assert_eq!(w.view.top_line, 7);
    keys(&mut w, "\x1bggzbz\x1b");
    assert_eq!(w.view.top_line, 0);
    keys(&mut w, "9999zt");
    assert_eq!((w.cursor_line(), w.view.top_line), (30, 27)); // Editable EOF line.
    assert_eq!(text(&w), original);
}

#[test]
fn one_status_line_reports_only_the_focused_document_in_nested_splits() {
    use ratatui::style::Color;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("right.txt");
    fs::write(&path, "first\nsecond").unwrap();
    let mut w = Workspace::new(Document::from_text("left"));
    open(&mut w, "vs", &path);
    keys(&mut w, ":split\nji!\x1b");
    let (width, height) = (161, 10);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let status = |terminal: &Terminal<TestBackend>| {
        let buffer = terminal.backend().buffer();
        (0..width)
            .map(|x| buffer[(x, height - 1)].symbol())
            .collect::<String>()
    };
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let row = status(&terminal);
    assert!(
        row.contains("NORMAL") && row.contains("right.txt [+]") && row.ends_with("2:1"),
        "{row}"
    );
    let buffer = terminal.backend().buffer();
    assert!((1..height - 1).any(|y| buffer[(81, y)].symbol() == "─"));
    let status_background = Color::Rgb(0x1e, 0x20, 0x30);
    assert_eq!(buffer[(width - 1, height - 1)].bg, status_background);
    assert!((1..height - 1).all(|y| (0..width).all(|x| buffer[(x, y)].bg != status_background)));

    keys(&mut w, "\x17h:");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let row = status(&terminal);
    assert!(
        row.contains("COMMAND") && row.contains("[No Name]") && row.ends_with("1:1"),
        "{row}"
    );
    assert!(!row.contains("right.txt") && !row.contains("[+]"), "{row}");
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(0, height - 1)].symbol(), " ");
    assert_eq!(buffer[(55, 3)].symbol(), ":");
}

#[test]
fn tabs_restore_layouts_and_share_text_without_sharing_open_buffer_lists() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("alpha.txt");
    let b = dir.path().join("beta.txt");
    fs::write(&a, "one\ntwo\nthree").unwrap();
    fs::write(&b, "second").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    let left = w.active_pane();
    let shared = w.active_document_id();
    open(&mut w, "vs", &b);
    let right = w.active_pane();
    let layout = w.layout_panes(80, 20);
    keys(&mut w, "\x17hji!\x1b\x17l");
    open(&mut w, "tabnew", &a);
    assert_eq!(w.tab_count(), 2);
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.active_document_id(), shared);
    assert!(text(&w).contains("!two"));
    keys(&mut w, "gg]b");
    assert_eq!(w.active_document_id(), shared);
    let mut terminal = Terminal::new(TestBackend::new(40, 9)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let row: String = (0..40)
        .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
        .collect();
    assert!(row.starts_with(" alpha.txt + "), "{row}");
    assert!(row.ends_with(" 1+  2+ "), "{row}");
    assert!(!row.contains("beta.txt"));
    keys(&mut w, "gT");
    assert_eq!(w.layout_panes(80, 20), layout);
    assert_eq!(w.active_pane(), right);
    keys(&mut w, "\x17h");
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.cursor_line(), 1);
    keys(&mut w, "2gt:tabclose\n");
    assert_eq!(w.tab_count(), 1);
    assert!(!w.confirming_buffer_close());
    assert_eq!(w.active_pane(), left);
    assert!(w.document.is_dirty());
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\ntwo\nthree");
}

#[test]
fn cycling_three_layouts_keeps_stable_windows_viewports_and_window_options() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared.txt");
    fs::write(
        &shared,
        format!("{}\n", "abcdefghij".repeat(16)).repeat(100),
    )
    .unwrap();
    let mut w = Workspace::open(&shared).unwrap();
    let left = w.active_pane();
    let buffer = w.active_document_id();
    w.layout_panes(80, 16);
    keys(&mut w, "12Gzz:vs\n");
    let right = w.active_pane();
    keys(&mut w, "]ow]os28Gzz");
    let right_top = w.view.top_line;
    let split = w.layout_panes(80, 16);

    open(&mut w, "tabnew", &shared);
    let second = w.active_pane();
    keys(&mut w, "40Gzz2");
    w.handle(Input::Control('d'));
    assert_eq!(w.cursor_line(), 41);
    open(&mut w, "tabnew", &shared);
    let third = w.active_pane();
    keys(&mut w, "60Gzz");
    let third_top = w.view.top_line;

    for _ in 0..3 {
        keys(&mut w, "1gt");
        assert_eq!(w.layout_panes(80, 16), split);
        assert!(w.next_spell_check().is_some());
        assert_eq!(
            (w.active_pane(), w.cursor_line(), w.view.top_line),
            (right, 27, right_top)
        );
        keys(&mut w, "j");
        assert_eq!(w.cursor_line(), 27); // The wrapped window moves within the logical line.
        assert!(w.view.cursor > w.document.line_start(27));
        keys(&mut w, "\x17pj");
        assert_eq!((w.active_pane(), w.cursor_line()), (left, 12));
        keys(&mut w, "12Gzz\x17p28Gzz2gt");
        assert!(w.next_spell_check().is_none());
        assert_eq!((w.active_pane(), w.cursor_line()), (second, 41));
        w.handle(Input::Control('u'));
        assert_eq!(w.cursor_line(), 39);
        w.handle(Input::Control('d'));
        assert_eq!(w.cursor_line(), 41);
        keys(&mut w, "3gt");
        assert_eq!(
            (w.active_pane(), w.cursor_line(), w.view.top_line),
            (third, 59, third_top)
        );
        assert_eq!(w.active_document_id(), buffer);
    }
}

#[test]
fn parked_windows_and_alternates_follow_edits_and_close_without_stale_windows() {
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared.txt");
    let other = dir.path().join("other.txt");
    let original = "text\n".repeat(50);
    fs::write(&shared, &original).unwrap();
    fs::write(&other, "other\n").unwrap();
    let mut w = Workspace::open(&shared).unwrap();
    let buffer = w.active_document_id();
    let first = w.active_pane();
    keys(&mut w, "12Gzz");
    open(&mut w, "tabnew", &shared);
    let second = w.active_pane();
    keys(&mut w, "24Gzz:vs\n36Gzz");
    let second_right = w.active_pane();
    open(&mut w, "e", &other);
    let exclusive = w.active_document_id();
    open(&mut w, "tabnew", &shared);
    let third = w.active_pane();
    keys(&mut w, "ggOinserted\x1b");
    assert_eq!(w.active_document_id(), buffer);
    assert_eq!(text(&w), format!("inserted\n{original}"));
    for (pane, expected) in [(first, 12), (second, 24)] {
        let (document, view) = w.pane_content(pane).unwrap();
        assert_eq!(document.line_of(view.cursor), expected);
    }
    keys(&mut w, "2gt");
    assert_eq!(
        (w.active_pane(), w.active_document_id()),
        (second_right, exclusive)
    );
    w.handle(Input::Control('6'));
    assert_eq!((w.active_document_id(), w.cursor_line()), (buffer, 36));
    keys(&mut w, ":tabclose\n");
    assert_eq!((w.tab_count(), w.active_pane()), (2, third));
    assert!(w.pane_content(second).is_none());
    assert!(w.pane_content(second_right).is_none());
    keys(&mut w, "u1gt");
    assert_eq!(
        (w.active_pane(), w.active_document_id(), w.cursor_line()),
        (first, buffer, 11)
    );
    assert_eq!(text(&w), original);
    open(&mut w, "e", &other);
    assert_ne!(w.active_document_id(), exclusive);
}

#[test]
fn tab_close_does_not_discard_until_all_exclusive_edits_are_resolved() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("first.txt");
    let b = dir.path().join("second.txt");
    fs::write(&a, "one").unwrap();
    fs::write(&b, "two").unwrap();
    let mut w = Workspace::new(Document::from_text("home"));
    open(&mut w, "tabnew", &a);
    keys(&mut w, "i!\x1b");
    let hidden = w.active_document_id();
    open(&mut w, "e", &b);
    keys(&mut w, "i?\x1b:tabclose\nd\x1b");
    assert_eq!(w.tab_count(), 2);
    assert_eq!(text(&w), "?two");
    keys(&mut w, "[b");
    assert_eq!(text(&w), "!one");
    keys(&mut w, "]b:tabclose\nd");
    let Some(Effect::SaveTabBuffer {
        document,
        request: save,
    }) = keys(&mut w, "s")
    else {
        panic!("expected a save request for the hidden buffer");
    };
    assert_eq!(document, hidden);
    assert_eq!(text(&w), "?two");
    w.finish_pane_save(document, w.active_pane(), save.write(), false);
    assert_eq!(w.tab_count(), 1);
    assert_eq!(text(&w), "home");
    assert_eq!(fs::read_to_string(a).unwrap(), "!one");
    assert_eq!(fs::read_to_string(b).unwrap(), "two");
}

#[test]
fn tab_close_save_conflict_keeps_tab_and_dirty_text() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("first.txt");
    fs::write(&a, "old").unwrap();
    let mut w = Workspace::new(Document::from_text("home"));
    open(&mut w, "tabnew", &a);
    let Some(Effect::SaveTabBuffer {
        document,
        request: save,
    }) = keys(&mut w, "i!\x1b:q\ns")
    else {
        panic!("expected tab close save request");
    };
    fs::write(&a, "external").unwrap();
    w.finish_pane_save(document, w.active_pane(), save.write(), false);
    assert_eq!(w.tab_count(), 2);
    assert!(w.message.contains("Save failed"), "{}", w.message);
    assert_eq!(text(&w), "!old");
    assert_eq!(fs::read_to_string(a).unwrap(), "external");
    keys(&mut w, ":tabclose\nd");
    assert_eq!(w.tab_count(), 1);
}

#[test]
fn closing_a_shared_buffer_only_removes_active_tab_membership() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("first.txt");
    fs::write(&a, "old").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "i!\x1b");
    let shared = w.active_document_id();
    open(&mut w, "tabnew", &a);
    keys(&mut w, ":bd\n");
    assert!(!w.confirming_buffer_close());
    assert_ne!(w.active_document_id(), shared);
    keys(&mut w, "gT");
    assert_eq!(w.active_document_id(), shared);
    assert_eq!(text(&w), "!old");
    keys(&mut w, "gt");
    open(&mut w, "e", &a);
    assert_eq!(w.active_document_id(), shared);
    assert_eq!(w.tab_count(), 2);
    assert_eq!(text(&w), "!old");
}
