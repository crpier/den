use den::{
    document::{Document, Transaction},
    editing::Input,
    terminal_ui,
    workspace::Workspace,
};
use ratatui::{Terminal, backend::TestBackend};
use std::{fs, path::Path};

fn replace(doc: &mut Document, text: &str) {
    doc.apply(Transaction::replace(0..doc.len(), text), 0, 0)
        .unwrap();
}
fn save(doc: &mut Document) {
    let saved = doc.prepare_save(0).unwrap().write().unwrap();
    doc.finish_save(saved);
}
fn text(doc: &Document) -> String {
    doc.snapshot().to_string()
}
fn sidecar(dir: &Path) -> std::path::PathBuf {
    fs::read_dir(dir).unwrap().next().unwrap().unwrap().path()
}

#[test]
fn save_reopen_restores_both_branches_and_the_saved_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("file");
    let state = tmp.path().join("state/undo");
    fs::write(&file, "start\r\n").unwrap();
    let mut doc = Document::open_with_history(&file, &state).unwrap();
    replace(&mut doc, "é\r\n");
    replace(&mut doc, "👩‍💻\r\n");
    doc.undo().unwrap();
    replace(&mut doc, "last\r\n");
    save(&mut doc);
    assert!(doc.take_history_warning().is_none());
    let mut doc = Document::open_with_history(&file, &state).unwrap();
    assert!(!doc.is_dirty());
    assert_eq!(doc.current_history_id(), 3);
    doc.undo().unwrap();
    assert!(doc.is_dirty());
    assert_eq!(doc.redo_branches(), [2, 3]);
    assert_eq!(doc.history_entry(1).unwrap().preferred_child, Some(3));
    assert_eq!(text(&doc), "é\r\n");
    doc.visit_history(2).unwrap();
    assert_eq!(text(&doc), "👩‍💻\r\n");
    doc.visit_history(3).unwrap();
    assert_eq!(text(&doc), "last\r\n");
    assert!(!doc.is_dirty());
    doc.visit_history(0).unwrap();
    assert_eq!(text(&doc), "start\r\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            sidecar(&state).metadata().unwrap().permissions().mode() & 0o077,
            0
        );
        assert_eq!(state.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[test]
fn save_snapshot_does_not_persist_later_unsaved_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("new");
    let state = tmp.path().join("undo");
    let mut doc = Document::open_with_history(&file, &state).unwrap();
    replace(&mut doc, "saved");
    let request = doc.prepare_save(0).unwrap();
    replace(&mut doc, "newer unsaved secret");
    doc.finish_save(request.write().unwrap());
    assert!(doc.is_dirty());
    assert!(
        !fs::read_to_string(sidecar(&state))
            .unwrap()
            .contains("secret")
    );
    let mut reopened = Document::open_with_history(&file, &state).unwrap();
    assert_eq!(text(&reopened), "saved");
    assert_eq!(reopened.history_len(), 2);
    reopened.undo().unwrap();
    assert_eq!(text(&reopened), "");
}

#[test]
fn outside_changes_and_malformed_branches_are_never_replayed() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("file");
    let state = tmp.path().join("undo");
    fs::write(&file, "old").unwrap();
    let mut doc = Document::open_with_history(&file, &state).unwrap();
    replace(&mut doc, "branch");
    doc.undo().unwrap();
    replace(&mut doc, "saved");
    save(&mut doc);
    fs::write(&file, "outside").unwrap();
    let mut changed = Document::open_with_history(&file, &state).unwrap();
    assert_eq!(changed.undo(), None);
    assert_eq!(text(&changed), "outside");
    fs::write(&file, "saved").unwrap();
    let sidecar = sidecar(&state);
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&sidecar).unwrap()).unwrap();
    json["nodes"][1]["changes"][0]["start"] = 999.into();
    fs::write(sidecar, serde_json::to_vec(&json).unwrap()).unwrap();
    let mut opened = Document::open_with_history(&file, &state).unwrap();
    assert_eq!(text(&opened), "saved");
    assert_eq!(opened.undo(), None);
    assert!(opened.take_history_warning().unwrap().contains("ignored"));
}

#[test]
fn failed_history_write_warns_without_invalidating_document_save() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("file");
    let state = tmp.path().join("not-a-directory");
    let mut doc = Document::open_with_history(&file, &state).unwrap();
    fs::write(&state, "cannot create here").unwrap();
    replace(&mut doc, "written");
    save(&mut doc);
    assert!(!doc.is_dirty());
    assert_eq!(fs::read_to_string(file).unwrap(), "written");
    assert!(doc.take_history_warning().unwrap().contains("not written"));
}

#[test]
fn history_preview_is_read_only_even_when_canceled_across_a_fork() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = Document::open(&dir.path().join("note")).unwrap();
    replace(&mut doc, "saved");
    save(&mut doc);
    doc.undo().unwrap();
    let mut w = Workspace::new(doc);
    for c in "iother".chars() {
        w.handle(Input::Char(c));
    }
    w.handle(Input::Escape);
    w.handle(Input::Left);
    let cursor = w.view.cursor;
    let revision = w.document.revision();
    for c in ":history".chars() {
        w.handle(Input::Char(c));
    }
    w.handle(Input::Enter);
    let mut terminal = Terminal::new(TestBackend::new(54, 10)).unwrap();
    for (key, expected) in [
        (Input::Up, "+ saved"),
        (Input::Home, "- other"),
        (Input::End, "+ other"),
    ] {
        w.handle(key);
        let frame = terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let screen = frame
            .buffer
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(screen.contains("1  from 0 saved"), "{screen}");
        assert!(screen.contains(expected), "{screen}");
    }
    w.handle(Input::Up);
    w.handle(Input::Escape);
    assert_eq!(w.history_selection, None);
    assert_eq!(text(&w.document), "other");
    assert_eq!(w.view.cursor, cursor);
    assert_eq!(w.document.revision(), revision);
    assert_eq!(
        w.document.history_entry(0).unwrap().preferred_child,
        Some(2)
    );
    assert!(w.document.is_dirty());
}

#[test]
fn history_preview_finds_the_difference_after_a_long_shared_prefix() {
    let mut w = Workspace::new(Document::from_text(""));
    let prefix = "α".repeat(500);
    replace(&mut w.document, &format!("{prefix}before"));
    replace(&mut w.document, &format!("{prefix}after"));
    w.history_selection = Some(1);
    let mut terminal = Terminal::new(TestBackend::new(54, 10)).unwrap();
    let frame = terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let screen = frame
        .buffer
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert!(screen.contains("before"), "{screen}");
    assert!(screen.contains("after"), "{screen}");
}

#[test]
fn history_explorer_shows_lineage_and_can_visit_a_sibling() {
    let mut w = Workspace::new(Document::from_text("original"));
    replace(&mut w.document, "branch-one");
    w.document.undo().unwrap();
    replace(&mut w.document, "branch-two");
    for c in ":history".chars() {
        w.handle(Input::Char(c));
    }
    w.handle(Input::Enter);
    assert_eq!(w.history_selection, Some(2));
    w.handle(Input::Char('k'));
    let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
    let frame = terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let rendered = frame
        .buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(rendered.contains("1  from 0"));
    assert!(rendered.contains("HISTORY"));
    assert!(rendered.contains("- branch-two"), "{rendered}");
    assert!(rendered.contains("+ branch-one"), "{rendered}");
    assert_eq!(text(&w.document), "branch-two");
    assert_eq!(w.document.current_history_id(), 2);
    w.handle(Input::Enter);
    assert_eq!(w.history_selection, None);
    assert_eq!(text(&w.document), "branch-one");
}
