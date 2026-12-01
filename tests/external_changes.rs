use den::{
    document::{Document, ExternalChange, Transaction},
    editing::{Command, Input},
    workspace::{Effect, Workspace},
};
use std::{fs, path::PathBuf};

fn fixture() -> (tempfile::TempDir, PathBuf, Document) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, "original\n").unwrap();
    let document = Document::open(&path).unwrap();
    (dir, path, document)
}

fn check(document: &mut Document) -> ExternalChange {
    let observation = document.prepare_file_check().unwrap().read().unwrap();
    document.observe_file(observation).unwrap()
}

fn ex(workspace: &mut Workspace, command: &str) -> Option<Effect> {
    workspace.handle(Input::Char(':'));
    for ch in command.chars() {
        workspace.handle(Input::Char(ch));
    }
    workspace.handle(Input::Enter)
}

#[test]
fn explicit_reload_refuses_dirty_text_unless_forced_even_when_disk_is_unchanged() {
    let (_dir, path, document) = fixture();
    let mut workspace = Workspace::new(document);
    workspace.handle(Input::Char('x'));
    assert!(ex(&mut workspace, "e").is_none());
    assert!(workspace.message.contains("Unsaved edits"));
    assert_eq!(workspace.document.snapshot().to_string(), "riginal\n");
    let Some(Effect::Reload(request)) = ex(&mut workspace, "edit!") else {
        panic!("expected reload")
    };
    assert!(workspace.execute(Command::Save).is_none());
    workspace.finish_reload(request.read());
    assert_eq!(workspace.document.snapshot().to_string(), "original\n");
    assert!(!workspace.document.is_dirty());
    assert_eq!(workspace.document.undo(), None);
    fs::write(path, "next\r\n").unwrap();
    let Some(Effect::Reload(request)) = ex(&mut workspace, "e") else {
        panic!("expected reload")
    };
    workspace.finish_reload(request.read());
    assert_eq!(workspace.document.snapshot().to_string(), "next\r\n");
}

#[test]
fn forced_reload_preserves_unsaved_text_when_read_fails_or_edits_overtake_it() {
    let (_dir, path, document) = fixture();
    let mut workspace = Workspace::new(document);
    workspace.handle(Input::Char('x'));
    fs::remove_file(&path).unwrap();
    let Some(Effect::Reload(request)) = ex(&mut workspace, "e!") else {
        panic!("expected reload")
    };
    workspace.finish_reload(request.read());
    assert!(workspace.message.contains("no longer exists"));
    fs::write(&path, [0xff]).unwrap();
    let Some(Effect::Reload(request)) = ex(&mut workspace, "e!") else {
        panic!("expected reload")
    };
    workspace.finish_reload(request.read());
    assert!(workspace.message.contains("Reload failed"));
    assert_eq!(workspace.document.snapshot().to_string(), "riginal\n");
    fs::write(path, "new on disk\n").unwrap();
    let Some(Effect::Reload(request)) = ex(&mut workspace, "e!") else {
        panic!("expected reload")
    };
    let result = request.read();
    workspace.handle(Input::Char('x'));
    workspace.finish_reload(result);
    assert!(workspace.message.contains("Reload canceled"));
    assert_eq!(workspace.document.snapshot().to_string(), "iginal\n");
    assert!(workspace.document.is_dirty());
}

#[test]
fn reload_updates_the_originating_document_even_after_switching_panes() {
    let (_dir, path, document) = fixture();
    let mut workspace = Workspace::new(document);
    workspace.handle(Input::Char('x'));
    let original = workspace.active_document_id();
    assert!(ex(&mut workspace, "split").is_none());
    let Some(Effect::Reload(request)) = ex(&mut workspace, "e!") else {
        panic!("expected reload")
    };
    fs::write(path, "external\n").unwrap();
    assert!(ex(&mut workspace, "new").is_none());
    let scratch = workspace.active_document_id();
    assert_ne!(original, scratch);
    workspace.finish_reload(request.read());
    assert_eq!(workspace.active_document_id(), scratch);
    assert!(workspace.document.is_empty());
    workspace.handle(Input::Control('k'));
    assert_eq!(workspace.active_document_id(), original);
    assert_eq!(workspace.document.snapshot().to_string(), "external\n");
    assert!(!workspace.document.is_dirty());
}

#[test]
fn clean_document_reloads_atomic_replacement_and_resets_history() {
    let (dir, path, mut document) = fixture();
    document
        .apply(Transaction::replace(0..0, "x"), 0, 1)
        .unwrap();
    document.undo().unwrap();
    let replacement = dir.path().join("replacement");
    fs::write(&replacement, "é\r\n").unwrap();
    fs::rename(replacement, &path).unwrap();
    let revision = document.revision();
    assert_eq!(check(&mut document), ExternalChange::Reloaded);
    assert_eq!(document.snapshot().to_string(), "é\r\n");
    assert_eq!(document.newline(), "\r\n");
    assert!(document.revision() > revision);
    assert!(!document.is_dirty());
    assert_eq!(document.undo(), None);
    assert_eq!(document.redo(), None);
    assert_eq!(check(&mut document), ExternalChange::Unchanged);
    let saved = document.prepare_save(0).unwrap().write().unwrap();
    document.finish_save(saved);
}

#[test]
fn dirty_document_keeps_text_history_and_disk_on_conflict() {
    let (_dir, path, mut document) = fixture();
    document
        .apply(Transaction::replace(0..0, "local "), 0, 6)
        .unwrap();
    fs::write(&path, "external").unwrap();
    assert_eq!(check(&mut document), ExternalChange::Conflict);
    assert_eq!(document.snapshot().to_string(), "local original\n");
    assert!(document.prepare_save(6).unwrap().write().is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "external");
    assert!(document.is_dirty());
    assert_eq!(document.undo(), Some(0));
    assert_eq!(check(&mut document), ExternalChange::Reloaded);
}

#[test]
fn save_checks_disk_at_execution_not_only_at_snapshot_time() {
    for remove in [false, true] {
        let (_dir, path, mut document) = fixture();
        document
            .apply(Transaction::replace(0..0, "local"), 0, 5)
            .unwrap();
        let request = document.prepare_save(5).unwrap();
        if remove {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, "external").unwrap();
        }
        assert!(request.write().is_err());
        assert!(document.is_dirty());
        if remove {
            assert!(!path.exists());
        } else {
            assert_eq!(fs::read_to_string(path).unwrap(), "external");
        }
    }
}

#[test]
fn newly_created_file_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new");
    let mut document = Document::open(&path).unwrap();
    let request = document.prepare_save(0).unwrap();
    fs::write(&path, "someone else's file").unwrap();
    assert!(request.write().is_err());
    assert_eq!(check(&mut document), ExternalChange::Conflict);
    assert_eq!(fs::read_to_string(path).unwrap(), "someone else's file");
}

#[test]
fn deletion_and_invalid_utf8_preserve_clean_document() {
    let (_dir, path, mut document) = fixture();
    fs::remove_file(&path).unwrap();
    assert_eq!(check(&mut document), ExternalChange::Missing);
    assert_eq!(document.snapshot().to_string(), "original\n");
    assert!(document.prepare_save(0).unwrap().write().is_err());
    fs::write(&path, [0xff]).unwrap();
    let observation = document.prepare_file_check().unwrap().read().unwrap();
    assert!(document.observe_file(observation).is_err());
    assert_eq!(document.snapshot().to_string(), "original\n");
    assert!(document.prepare_save(0).unwrap().write().is_err());
    fs::write(&path, "restored").unwrap();
    assert_eq!(check(&mut document), ExternalChange::Reloaded);
}

#[test]
fn observations_overtaken_by_edits_or_saves_are_discarded() {
    let (_dir, path, mut document) = fixture();
    fs::write(&path, "external").unwrap();
    let stale = document.prepare_file_check().unwrap().read().unwrap();
    document
        .apply(Transaction::replace(0..0, "local"), 0, 5)
        .unwrap();
    assert_eq!(
        document.observe_file(stale).unwrap(),
        ExternalChange::Unchanged
    );
    assert_eq!(document.snapshot().to_string(), "localoriginal\n");
    fs::write(&path, "original\n").unwrap();
    let stale = document.prepare_file_check().unwrap().read().unwrap();
    let saved = document.prepare_save(5).unwrap().write().unwrap();
    document.finish_save(saved);
    assert_eq!(
        document.observe_file(stale).unwrap(),
        ExternalChange::Unchanged
    );
    assert_eq!(check(&mut document), ExternalChange::Unchanged);
    assert!(!document.is_dirty());
}

#[test]
fn workspace_clamps_cursor_after_reload_and_save_quit_stays_on_conflict() {
    let (_dir, path, document) = fixture();
    let mut workspace = Workspace::new(document);
    workspace.view.cursor = 7;
    workspace.view.top_line = 99;
    fs::write(&path, "é").unwrap();
    let observation = workspace.prepare_file_check().unwrap().read();
    workspace.finish_file_check(observation);
    assert_eq!(workspace.view.cursor, 0);
    assert_eq!(workspace.view.top_line, 0);
    assert!(workspace.message.contains("Reloaded"));
    workspace.execute(Command::Delete);
    fs::write(&path, "external").unwrap();
    let Some(Effect::Save {
        request,
        quit_after,
    }) = workspace.execute(Command::SaveQuit)
    else {
        panic!("missing save request");
    };
    assert!(workspace.prepare_file_check().is_none());
    workspace.finish_save(request.write(), quit_after);
    assert!(!workspace.should_quit);
    assert!(workspace.document.is_dirty());
    assert!(workspace.message.contains("save refused"));
}

#[test]
fn background_save_baseline_tracks_snapshot_not_newer_edits() {
    let (_dir, path, mut document) = fixture();
    document
        .apply(Transaction::replace(0..0, "first "), 0, 6)
        .unwrap();
    let request = document.prepare_save(6).unwrap();
    document
        .apply(Transaction::replace(0..0, "second "), 6, 7)
        .unwrap();
    document.finish_save(request.write().unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "first original\n");
    assert_eq!(check(&mut document), ExternalChange::Unchanged);
    assert!(document.is_dirty());
    let saved = document.prepare_save(7).unwrap().write().unwrap();
    document.finish_save(saved);
    assert_eq!(fs::read_to_string(path).unwrap(), "second first original\n");
    assert!(!document.is_dirty());
}

#[test]
fn reload_in_insert_mode_starts_a_fresh_undo_group() {
    use den::editing::{Input, Mode};
    let (_dir, path, document) = fixture();
    let mut workspace = Workspace::new(document);
    workspace.handle(Input::Char('i'));
    fs::write(&path, "new").unwrap();
    let observation = workspace.prepare_file_check().unwrap().read();
    workspace.finish_file_check(observation);
    assert_eq!(workspace.modal.mode(), Mode::Insert);
    workspace.handle(Input::Char('x'));
    workspace.handle(Input::Escape);
    workspace.execute(Command::Undo);
    assert_eq!(workspace.document.snapshot().to_string(), "new");
    assert!(!workspace.document.is_dirty());
}

#[cfg(unix)]
#[test]
fn replaced_path_symlink_is_not_followed_or_overwritten() {
    use std::os::unix::fs::symlink;
    let (dir, path, mut document) = fixture();
    let request = document.prepare_save(0).unwrap();
    let other = dir.path().join("other");
    fs::write(&other, "original\n").unwrap();
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(request.write().is_err());
    assert!(document.prepare_file_check().unwrap().read().is_err());
    assert!(fs::symlink_metadata(path).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(other).unwrap(), "original\n");
}
