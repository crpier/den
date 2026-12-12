use den::{
    document::Document,
    editing::Input,
    terminal_ui,
    workspace::{Effect, Workspace},
};
use ratatui::{Terminal, backend::TestBackend};
use std::fs;

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for key in text.chars() {
        assert!(effect.is_none());
        effect = w.handle(match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x03' => Input::Control('c'),
            '\x13' => Input::Control('s'),
            c => Input::Char(c),
        });
    }
    effect
}

fn save(w: &mut Workspace, command: &str) {
    let Some(Effect::Save {
        request,
        quit_after,
    }) = keys(w, command)
    else {
        panic!("expected a save: {}", w.message);
    };
    w.finish_pane_save(
        w.active_document_id(),
        w.active_pane(),
        request.write(),
        quit_after,
    );
}

fn compare(w: &mut Workspace) {
    let Some(Effect::Reload(check)) = keys(w, ":compare\n") else {
        panic!("{}", w.message)
    };
    w.finish_reload(check.read());
}

fn screen(w: &mut Workspace) -> String {
    screen_at(w, 100, 25)
}

fn screen_at(w: &mut Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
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

#[test]
fn first_save_preserves_the_buffer_splits_and_undo_even_after_cancel_or_failure() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("some notes.md");
    let mut w = Workspace::new(Document::from_text(""));
    w.set_scratch_history_dir(Some(root.path().join("history")));
    let id = w.active_document_id();
    let first = w.active_pane();
    keys(&mut w, "iαβ\x13");
    assert_eq!(w.prompt().unwrap().text, "w ");
    keys(&mut w, "\x03:vsplit\n:w\n");
    assert_eq!(w.prompt().unwrap().text, "w ");
    fs::write(&path, "taken").unwrap();
    save(&mut w, &format!("{}\n", path.display()));
    assert_eq!(fs::read_to_string(&path).unwrap(), "taken");
    assert!(w.document.path().is_none() && w.document.is_dirty());
    fs::remove_file(&path).unwrap();
    save(&mut w, &format!(":w {}\n", path.display()));
    assert_eq!(w.active_document_id(), id);
    assert_eq!(w.pane_count(), 2);
    assert_eq!(
        w.pane_content(first).unwrap().0.path(),
        Some(path.as_path())
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "αβ");
    assert!(!w.document.is_dirty());
    keys(&mut w, "u");
    assert!(w.document.is_empty() && w.document.is_dirty());
    let mut reopened = Document::open_with_history(&path, &root.path().join("history")).unwrap();
    assert!(reopened.undo().is_some());
    assert!(reopened.is_empty());
}

#[test]
fn save_on_close_can_name_scratch_and_cancel_without_losing_it() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("notes");
    let mut w = Workspace::new(Document::from_text(""));
    keys(&mut w, "inotes\x1b:bd\ns\x03");
    assert!(!w.confirming_buffer_close());
    assert!(w.document.is_dirty());
    let id = w.active_document_id();
    keys(&mut w, ":bd\ns");
    save(&mut w, &format!("{}\n", path.display()));
    assert_ne!(w.active_document_id(), id);
    assert_eq!(fs::read_to_string(path).unwrap(), "notes");
    assert!(!w.should_quit);
}

#[test]
fn session_review_lists_hidden_buffers_visits_and_saves_them_without_force_quit() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.txt");
    let b = root.path().join("b.txt");
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "ifirst\x1b:tabnew\nisecond\x1b:qa\n");
    let display = screen(&mut w);
    assert!(display.contains("second") && display.contains("a.txt"));
    keys(&mut w, "j");
    screen(&mut w);
    keys(&mut w, "\n");
    assert_eq!(w.document.path(), Some(a.as_path()));
    keys(&mut w, ":qa\n");
    screen(&mut w);
    let Some(Effect::SaveTabBuffer { document, request }) = keys(&mut w, "a") else {
        panic!()
    };
    w.finish_pane_save(document, w.active_pane(), request.write(), false);
    assert!(w.next_close_save().is_none());
    assert_eq!(w.prompt().unwrap().text, "w ");
    let Some(Effect::SaveTabBuffer { document, request }) =
        keys(&mut w, &format!("{}\n", b.display()))
    else {
        panic!()
    };
    w.finish_pane_save(document, w.active_pane(), request.write(), false);
    assert!(w.should_quit);
    assert_eq!(fs::read_to_string(a).unwrap(), "first");
    assert_eq!(fs::read_to_string(b).unwrap(), "second");
}

#[test]
fn first_write_racing_an_open_keeps_a_single_file_buffer_in_either_order() {
    for save_first in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("notes");
        let mut w = Workspace::new(Document::from_text(""));
        let scratch = w.active_document_id();
        let pane = w.active_pane();
        let Some(Effect::Save { request, .. }) =
            keys(&mut w, &format!("inotes\x1b:w {}\n", path.display()))
        else {
            panic!()
        };
        let Some(Effect::Open(open)) = keys(&mut w, &format!(":e {}\n", path.display())) else {
            panic!()
        };
        let saved = request.write().unwrap();
        let opened = open.read(None);
        if save_first {
            w.finish_pane_save(scratch, pane, Ok(saved), false);
            w.finish_open(opened);
            assert_eq!(w.active_document_id(), scratch);
        } else {
            w.finish_open(opened);
            w.finish_pane_save(scratch, pane, Ok(saved), false);
            assert_ne!(w.active_document_id(), scratch);
            keys(&mut w, "[b");
            assert!(w.document.path().is_none() && w.document.is_dirty());
        }
        assert_eq!(w.document.line(0), "notes");
    }
}

#[test]
fn reconsidering_a_disk_change_keeps_undo_and_save_guards() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("one");
    fs::write(&file, "a\r\nb\r\nc").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    keys(&mut w, "ix\x1b");
    compare(&mut w);
    keys(&mut w, "m\nu");
    assert!(
        !w.document.is_dirty(),
        "the previous saved revision still exists"
    );
    keys(&mut w, "ix\x1b");
    fs::write(&file, "intro\r\nxa\r\nb\r\n").unwrap();
    compare(&mut w);
    assert!(w.prepare_file_check().is_none());
    keys(&mut w, "tt\n");
    assert_eq!(w.document.snapshot().to_string(), "intro\r\nxa\r\nb\r\n");
    assert!(!w.document.is_dirty());
    keys(&mut w, "u");
    assert_eq!(w.document.snapshot().to_string(), "xa\r\nb\r\nc");
    assert!(w.document.is_dirty());
    save(&mut w, ":recreate\n");
    assert!(w.document.is_dirty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "intro\r\nxa\r\nb\r\n");
}

#[test]
fn conflict_review_is_cancelable_undoable_and_does_not_authorize_another_disk_change() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("shared");
    let copy = root.path().join("mine");
    fs::write(&path, "original\nsame\nend\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "ccmine\x1b");
    fs::write(&path, "theirs\nsame\nnew end\n").unwrap();
    save(&mut w, ":w\n");
    assert!(w.message.contains(":compare"));
    save(&mut w, &format!(":w {}\n", copy.display()));
    assert_eq!(fs::read_to_string(copy).unwrap(), "mine\nsame\nend\n");
    assert!(w.document.is_dirty());
    compare(&mut w);
    let display = screen(&mut w);
    assert!(display.contains("mine") && display.contains("theirs"));
    keys(&mut w, "tt\x1b");
    assert_eq!(w.document.line(0), "mine");
    compare(&mut w);
    keys(&mut w, "mt\n");
    assert_eq!(w.document.snapshot().to_string(), "mine\nsame\nnew end\n");
    keys(&mut w, "u");
    assert_eq!(w.document.line(2), "end");
    fs::write(&path, "third version").unwrap();
    save(&mut w, ":w\n");
    assert!(w.message.contains("refused"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "third version");
    fs::remove_file(&path).unwrap();
    save(&mut w, ":recreate\n");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine\nsame\nend\n");
    assert!(!w.document.is_dirty());
}

#[test]
fn narrow_close_review_keeps_tab_identity_and_the_start_of_scratch_text() {
    let root = tempfile::tempdir().unwrap();
    let long = root
        .path()
        .join("an-unusually-long-filename-for-the-hidden-buffer.txt");
    let mut w = Workspace::open(&long).unwrap();
    keys(
        &mut w,
        "ifirst\x1b:tabnew\nileading snippet of a very long scratch first line\x1b:qa\n",
    );
    let display = screen_at(&mut w, 44, 10);
    assert!(display.contains("Tab 1") && display.contains("the-hidden-buffer.txt"));
    assert!(display.contains("Tab 2") && display.contains("leading snippet"));
    assert!(display.contains("Enter Visit") && display.contains("Esc Cancel"));
}

#[test]
fn save_all_continues_without_a_redraw_between_writes() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.txt");
    let b = root.path().join("b.txt");
    fs::write(&b, "before").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "ifirst\x1b");
    let Some(Effect::Open(open)) = keys(&mut w, &format!(":tabnew {}\n", b.display())) else {
        panic!()
    };
    w.finish_open(open.read(None));
    keys(&mut w, "isecond\x1b:qa\n");
    screen(&mut w);
    let Some(Effect::SaveTabBuffer { document, request }) = keys(&mut w, "a") else {
        panic!()
    };
    assert!(screen(&mut w).contains("Saving"));
    w.finish_pane_save(document, w.active_pane(), request.write(), false);
    let (document, request) = w
        .next_close_save()
        .expect("second write without a new frame");
    w.finish_pane_save(document, w.active_pane(), request.write(), false);
    assert!(w.should_quit);
    assert_eq!(fs::read_to_string(a).unwrap(), "first");
    assert_eq!(fs::read_to_string(b).unwrap(), "secondbefore");
}

#[test]
fn failed_save_on_quit_visits_the_buffer_that_needs_recovery() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("shared.txt");
    fs::write(&file, "base").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    keys(&mut w, "ccmine\x1b:tabnew\n");
    fs::write(&file, "theirs").unwrap();
    let Some(Effect::SaveTabBuffer { document, request }) = keys(&mut w, ":qa\ns") else {
        panic!()
    };
    w.finish_pane_save(document, w.active_pane(), request.write(), false);
    assert!(!w.should_quit);
    assert_eq!(w.document.path(), Some(file.as_path()));
    assert_eq!(w.document.line(0), "mine");
    assert!(w.message.contains(":compare"));
    compare(&mut w);
    assert!(screen(&mut w).contains("theirs"));
}

#[test]
fn tab_close_saves_a_hidden_buffer_without_releasing_an_unrelated_pending_save() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home.txt");
    let hidden = root.path().join("hidden.txt");
    fs::write(&home, "home\nkeep\n").unwrap();
    fs::write(&hidden, "before\n").unwrap();
    let mut w = Workspace::open(&home).unwrap();
    let home_document = w.active_document_id();
    let home_pane = w.active_pane();
    let Some(Effect::Save {
        request: home_save,
        quit_after,
    }) = keys(&mut w, "j2l:w\n")
    else {
        panic!("expected a save for home: {}", w.message);
    };
    let Some(Effect::Open(open)) = keys(&mut w, &format!(":tabnew {}\n", hidden.display())) else {
        panic!("expected to open the second tab: {}", w.message);
    };
    w.finish_open(open.read(None));
    keys(&mut w, "ccafter\x1b");
    let Some(Effect::Open(open)) = keys(&mut w, &format!(":e {}\n", home.display())) else {
        panic!("expected to open home in the second tab: {}", w.message);
    };
    w.finish_open(open.read(None));
    keys(&mut w, "ggi!\x1b:tabclose\n");
    assert!(screen(&mut w).contains("hidden.txt"));
    let Some(Effect::SaveTabBuffer { document, request }) = keys(&mut w, "s") else {
        panic!("expected a save for the hidden file: {}", w.message);
    };
    assert_eq!(w.document.path(), Some(home.as_path()));
    w.finish_pane_save(
        document,
        w.active_pane(),
        Ok(request.write().unwrap()),
        false,
    );
    assert_eq!(w.tab_count(), 1);
    assert!(!w.should_quit);
    assert_eq!(w.active_pane(), home_pane);
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
    assert_eq!(w.document.snapshot().to_string(), "!home\nkeep\n");
    assert!(w.document.is_dirty());
    assert_eq!(fs::read(&hidden).unwrap(), b"after\n");
    assert_eq!(fs::read(&home).unwrap(), b"home\nkeep\n");
    assert!(keys(&mut w, ":w\n").is_none());
    assert!(w.message.contains("already in progress"), "{}", w.message);

    w.finish_pane_save(
        home_document,
        home_pane,
        Ok(home_save.write().unwrap()),
        quit_after,
    );
    assert!(w.document.is_dirty());
    assert_eq!(fs::read(&home).unwrap(), b"home\nkeep\n");
    assert_eq!(fs::read(&hidden).unwrap(), b"after\n");
}

#[test]
fn narrow_disk_review_shows_apply_cancel_and_scroll_without_clipping() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("shared.txt");
    fs::write(
        &file,
        "ours, with a long line that needs a repeatable horizontal offset",
    )
    .unwrap();
    let mut w = Workspace::open(&file).unwrap();
    fs::write(
        &file,
        "theirs, with a long line that needs a repeatable horizontal offset",
    )
    .unwrap();
    compare(&mut w);
    let display = screen_at(&mut w, 42, 10);
    assert!(display.contains("Enter Apply") && display.contains("Esc Cancel"));
    assert!(display.contains("m Keep mine") && display.contains("t Take disk"));
    assert!(display.contains("hjkl scroll"));
    for _ in 0..30 {
        keys(&mut w, "l");
    }
    let display = screen_at(&mut w, 42, 10);
    assert!(
        display.contains("offset"),
        "scroll must not go past the last text"
    );
}

#[tokio::test]
async fn save_all_and_buffer_close_leave_explorer_ops_for_explicit_review() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("source.txt");
    let new_file = root.path().join("pending.txt");
    fs::write(&file, "base").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    keys(
        &mut w,
        &format!(":project {}\nccmine\x1b", root.path().display()),
    );
    let Some(Effect::Explorer(open)) = keys(&mut w, " e") else {
        panic!("expected Explorer: {}", w.message);
    };
    w.finish_explorer(open.run().await);
    let explorer = w.active_document_id();
    assert!(keys(&mut w, ":%s/source/other/g\n").is_none());
    assert!(screen(&mut w).contains("Substitute needs an editable document"));
    w.handle(Input::Control('c'));
    let export = root.path().join("unexpected.txt");
    assert!(keys(&mut w, &format!(":w {}\n", export.display())).is_none());
    assert_eq!(w.message, "Focus a writable document to save");
    assert!(!w.reviewing_explorer() && !export.exists());
    keys(&mut w, "opending.txt\x1bQ:qa\n");
    assert!(screen(&mut w).contains("Explorer:"));
    let Some(Effect::SaveTabBuffer { document, request }) = keys(&mut w, "a") else {
        panic!("Save all should start with the text file");
    };
    assert!(screen(&mut w).contains("Saving"));
    w.finish_pane_save(document, w.active_pane(), request.write(), false);
    assert!(w.next_close_save().is_none());
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
    assert_eq!(w.active_document_id(), explorer);
    assert!(w.prompt().is_none() && !w.should_quit);
    assert!(!new_file.exists());
    assert!(w.message.contains("retry :qa"));
    assert!(screen(&mut w).contains("New file  pending.txt"));

    keys(&mut w, "\x1b:bd\n");
    assert!(screen(&mut w).contains("Close buffer:"));
    keys(&mut w, "s");
    assert!(w.prompt().is_none() && !new_file.exists());
    assert!(w.message.contains("retry :bd"));
    assert!(screen(&mut w).contains("New file  pending.txt"));
    let Some(Effect::Explorer(apply)) = keys(&mut w, "\n") else {
        panic!("expected explicit Explorer apply");
    };
    w.finish_explorer(apply.run().await);
    assert!(new_file.exists());
    keys(&mut w, ":qa\n");
    assert!(w.should_quit);
}

#[test]
fn narrow_prompts_explain_save_as_and_command_preview_keys() {
    let mut w = Workspace::new(Document::from_text("notes"));
    keys(&mut w, "\x13");
    let display = screen_at(&mut w, 41, 10);
    assert!(display.contains("Save as") && display.contains("Ctrl-c"));
    keys(&mut w, "\x03:gitdiffa");
    let display = screen_at(&mut w, 41, 10);
    assert!(display.contains("↑↓ preview · Tab fill"));
    w.handle(Input::Down);
    let display = screen_at(&mut w, 41, 10);
    assert!(display.contains("Esc restore · Tab keep"));
    keys(&mut w, "\x03:e");
    let display = screen_at(&mut w, 41, 10);
    assert!(display.contains("↑↓ preview · Enter runs input"));
    assert!(!display.contains("Tab fill"));
}
