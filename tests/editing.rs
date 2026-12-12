use den::{
    document::{Document, Edit, Transaction},
    editing::{Input, Mode},
    workspace::{Effect, Workspace},
};

fn type_keys(workspace: &mut Workspace, keys: &str) {
    for c in keys.chars() {
        workspace.handle(Input::Char(c));
    }
}
fn text(workspace: &Workspace) -> String {
    workspace.document.snapshot().to_string()
}

#[test]
fn insertion_is_one_undo_step_and_redo_restores_the_normal_cursor() {
    let mut w = Workspace::new(Document::from_text("hello"));
    type_keys(&mut w, "iRust ");
    w.handle(Input::Escape);
    assert_eq!(text(&w), "Rust hello");
    assert_eq!(w.view.cursor, 4);
    type_keys(&mut w, "u");
    assert_eq!(text(&w), "hello");
    assert_eq!(w.view.cursor, 0);
    w.handle(Input::Control('r'));
    assert_eq!(text(&w), "Rust hello");
    assert_eq!(w.view.cursor, 4);
}

#[test]
fn grapheme_motion_deletion_and_backspace_do_not_split_combined_characters() {
    let mut w = Workspace::new(Document::from_text("a\u{301}👩‍💻界z"));
    type_keys(&mut w, "l");
    assert_eq!(w.view.cursor, "a\u{301}".len());
    type_keys(&mut w, "x");
    assert_eq!(text(&w), "a\u{301}界z");
    type_keys(&mut w, "u");
    assert_eq!(text(&w), "a\u{301}👩‍💻界z");
    type_keys(&mut w, "i");
    w.handle(Input::Backspace);
    assert_eq!(text(&w), "👩‍💻界z");
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn vertical_motion_preserves_desired_display_column_across_short_lines() {
    let mut w = Workspace::new(Document::from_text("abcdef\nx\nabcdef"));
    type_keys(&mut w, "llllj");
    assert_eq!(w.view.cursor, 7);
    type_keys(&mut w, "j");
    assert_eq!(w.view.cursor, 13);
    type_keys(&mut w, "kk");
    assert_eq!(w.view.cursor, 4);
}

#[test]
fn normal_mode_stops_on_last_grapheme_insert_can_use_end_of_line() {
    let mut w = Workspace::new(Document::from_text("ab\ncd"));
    type_keys(&mut w, "$llll");
    assert_eq!(w.view.cursor, 1);
    type_keys(&mut w, "A!");
    w.handle(Input::Escape);
    assert_eq!(text(&w), "ab!\ncd");
    assert_eq!(w.view.cursor, 2);
}

#[test]
fn crlf_newlines_and_backspace_are_atomic() {
    let mut w = Workspace::new(Document::from_text("one\r\ntwo\r\n"));
    type_keys(&mut w, "A");
    w.handle(Input::Enter);
    type_keys(&mut w, "new");
    w.handle(Input::Escape);
    assert_eq!(text(&w), "one\r\nnew\r\ntwo\r\n");
    type_keys(&mut w, "u");
    assert_eq!(text(&w), "one\r\ntwo\r\n");
    type_keys(&mut w, "ji");
    w.handle(Input::Backspace);
    w.handle(Input::Escape);
    assert_eq!(text(&w), "onetwo\r\n");
}

#[test]
fn open_lines_above_and_below_and_delete_line() {
    let mut w = Workspace::new(Document::from_text("one\ntwo"));
    type_keys(&mut w, "ozero");
    w.handle(Input::Escape);
    assert_eq!(text(&w), "one\nzero\ntwo");
    type_keys(&mut w, "uOtop");
    w.handle(Input::Escape);
    assert_eq!(text(&w), "top\none\ntwo");
    type_keys(&mut w, "dd");
    assert_eq!(text(&w), "one\ntwo");
    type_keys(&mut w, "Gdd");
    assert_eq!(text(&w), "one\n");
}

#[test]
fn bracketed_paste_is_literal_not_commands_and_newlines_follow_document_style() {
    let mut w = Workspace::new(Document::from_text("a\r\n"));
    w.handle(Input::Paste(":q!".into()));
    assert_eq!(text(&w), "a\r\n");
    assert!(!w.should_quit);
    type_keys(&mut w, "i");
    w.handle(Input::Paste(":q!\nx\r\ny".into()));
    w.handle(Input::Escape);
    assert_eq!(text(&w), ":q!\r\nx\r\nya\r\n");
    type_keys(&mut w, "u");
    assert_eq!(text(&w), "a\r\n");
}

#[test]
fn dirty_quit_is_refused_and_force_quit_is_explicit() {
    let mut w = Workspace::new(Document::from_text(""));
    type_keys(&mut w, "ix");
    w.handle(Input::Escape);
    type_keys(&mut w, ":q");
    w.handle(Input::Enter);
    assert!(!w.should_quit);
    assert!(w.message.contains("Unsaved"));
    assert!(w.confirming_buffer_close());
    w.handle(Input::Escape);
    type_keys(&mut w, ":q!");
    w.handle(Input::Enter);
    assert!(w.should_quit);
}

#[test]
fn command_prompt_can_be_cancelled_and_unknown_commands_are_not_executed() {
    let mut w = Workspace::new(Document::from_text("abc"));
    type_keys(&mut w, ":w");
    w.handle(Input::Escape);
    assert_eq!(w.prompt().unwrap().mode, Mode::Normal);
    w.handle(Input::Escape);
    assert_eq!(w.modal.mode(), Mode::Normal);
    type_keys(&mut w, ":!rm anything");
    w.handle(Input::Enter);
    assert!(w.message.contains("Not implemented"));
    assert_eq!(text(&w), "abc");
}

#[test]
fn snapshot_save_does_not_mark_newer_edits_clean_or_quit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "old").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    type_keys(&mut w, "A one");
    w.handle(Input::Escape);
    let Some(Effect::Save {
        request,
        quit_after,
    }) = w.execute(den::editing::Command::SaveQuit)
    else {
        panic!("missing save");
    };
    type_keys(&mut w, "A two");
    w.handle(Input::Escape);
    w.finish_save(request.write(), quit_after);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old one");
    assert!(w.document.is_dirty());
    assert!(!w.should_quit);
    type_keys(&mut w, "u");
    assert_eq!(text(&w), "old one");
    assert!(!w.document.is_dirty());
}

#[test]
fn failed_save_preserves_dirty_state_and_does_not_quit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing/a");
    let mut w = Workspace::open(&path).unwrap();
    type_keys(&mut w, "ix");
    w.handle(Input::Escape);
    let Some(Effect::Save {
        request,
        quit_after,
    }) = w.execute(den::editing::Command::SaveQuit)
    else {
        panic!()
    };
    w.finish_save(request.write(), quit_after);
    assert!(w.document.is_dirty());
    assert!(!w.should_quit);
    assert!(w.message.contains("failed"));
}

#[test]
fn no_name_save_requests_a_path_and_retains_text() {
    let mut w = Workspace::new(Document::from_text("hello"));
    assert!(w.execute(den::editing::Command::Save).is_none());
    assert_eq!(w.prompt().unwrap().text, "w ");
    assert_eq!(text(&w), "hello");
}

#[test]
fn viewport_tracks_cursor_vertically_and_horizontally() {
    let mut w = Workspace::new(Document::from_text("0123456789\na\nb\nc"));
    type_keys(&mut w, "$");
    w.ensure_visible(4, 2);
    assert_eq!(w.view.left_column, 6);
    type_keys(&mut w, "G");
    w.ensure_visible(4, 2);
    assert_eq!(w.view.top_line, 2);
    assert_eq!(w.view.left_column, 0);
    type_keys(&mut w, "gg");
    w.ensure_visible(4, 2);
    assert_eq!(w.view.top_line, 0);
}

#[test]
fn compound_transaction_is_atomic_and_one_undo_step() {
    let mut d = Document::from_text("hello");
    d.apply(
        Transaction {
            edits: vec![
                Edit {
                    range: 0..0,
                    text: "[".into(),
                },
                Edit {
                    range: 6..6,
                    text: "]".into(),
                },
            ],
        },
        0,
        1,
    )
    .unwrap();
    assert_eq!(d.snapshot().to_string(), "[hello]");
    assert_eq!(d.undo(), Some(0));
    assert_eq!(d.snapshot().to_string(), "hello");
    assert_eq!(d.redo(), Some(1));
    assert_eq!(d.snapshot().to_string(), "[hello]");
}

#[test]
fn invalid_transaction_does_not_partially_apply_or_commit_history() {
    let mut d = Document::from_text("é");
    let revision = d.revision();
    let result = d.apply(
        Transaction {
            edits: vec![
                Edit {
                    range: 0..0,
                    text: "a".into(),
                },
                Edit {
                    range: 2..2,
                    text: "x".into(),
                },
            ],
        },
        0,
        0,
    );
    assert!(result.is_err());
    assert_eq!(d.snapshot().to_string(), "é");
    assert_eq!(d.revision(), revision);
    assert_eq!(d.undo(), None);
}

#[test]
fn undo_after_editing_creates_a_branch_and_retains_the_old_one() {
    let mut d = Document::from_text("");
    d.apply(Transaction::replace(0..0, "a"), 0, 1).unwrap();
    let snapshot = d.snapshot();
    d.undo();
    d.apply(Transaction::replace(0..0, "b"), 0, 1).unwrap();
    assert_eq!(snapshot.to_string(), "a");
    d.undo();
    let branches = d.redo_branches();
    assert_eq!(branches.len(), 2);
    assert!(d.choose_redo_branch(branches[0]));
    d.redo();
    assert_eq!(d.snapshot().to_string(), "a");
    d.undo();
    assert!(d.choose_redo_branch(branches[1]));
    d.redo();
    assert_eq!(d.snapshot().to_string(), "b");
    assert!(!d.choose_redo_branch(0));
}

#[test]
fn line_conventions_are_explicit_for_empty_text_crlf_and_eof() {
    for (text, lines) in [("", 1), ("x", 1), ("x\n", 2), ("x\r\n", 2), ("\n\n", 3)] {
        let d = Document::from_text(text);
        assert_eq!(d.line_count(), lines, "{text:?}");
        assert_eq!(d.line_of(d.len()), lines - 1);
        assert_eq!(d.line(lines - 1), if text == "x" { "x" } else { "" });
    }
}
