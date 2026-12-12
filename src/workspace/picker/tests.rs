use super::*;
use crate::document::{Diagnostic, Severity};

fn diagnostic(range: std::ops::Range<usize>, line: usize, message: &str) -> Diagnostic {
    Diagnostic {
        range,
        line,
        severity: Severity::Warning,
        message: message.into(),
        source: None,
    }
}

#[test]
fn resume_restores_the_top_row_and_selection_after_a_successful_open() {
    let dir = tempfile::tempdir().unwrap();
    for i in 1..=12 {
        std::fs::write(dir.path().join(format!("f{i:02}")), "content").unwrap();
    }
    let mut w = Workspace::open(&dir.path().join("f01")).unwrap();
    let mut work = w.start_filesystem_picker();
    while let Some(Effect::Picker(request)) = work {
        work = w.finish_picker(request.run());
    }
    let picker = w.picker.as_mut().unwrap();
    picker.selected = 9;
    assert_eq!(picker.layout_results(4), 6..10);
    picker.selected = 7;
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected file open");
    };
    w.finish_open(open.read(None));
    std::fs::write(dir.path().join("f00"), "new").unwrap();
    let mut work = w.resume_picker();
    while let Some(Effect::Picker(request)) = work {
        work = w.finish_picker(request.run());
    }
    let picker = w.picker.as_mut().unwrap();
    assert_eq!(picker.label(picker.selection()), Some("f08"));
    assert_eq!(picker.layout_results(4), 7..11);
}

#[test]
fn diagnostics_picker_includes_hidden_buffers_and_lands_on_exact_current_issue() {
    let dir = tempfile::tempdir().unwrap();
    let hidden = dir.path().join("hidden.rs");
    std::fs::write(&hidden, "line one\nα issue\n").unwrap();
    let mut w = Workspace::open(&hidden).unwrap();
    w.document
        .set_diagnostics(Arc::from([diagnostic(12..17, 1, "hidden warning")]));
    let hidden_id = w.active_document_id();
    let next = dir.path().join("next.rs");
    std::fs::write(&next, "active\n").unwrap();
    let Some(Effect::Open(open)) =
        w.request_open(next, None, crate::workspace::panes::OpenIntent::Edit)
    else {
        panic!("expected open");
    };
    w.finish_open(open.read(None));
    let active = w.active_document_id();
    w.document
        .set_diagnostics(Arc::from([diagnostic(0..6, 0, "active warning")]));
    assert_eq!(w.pane_count(), 1);

    assert!(w.start_diagnostics_picker().is_none());
    assert_eq!(w.picker().unwrap().len(), 2);
    let Some(Effect::Picker(filter)) = w.picker_input(Input::Paste("hidden warning".into())) else {
        panic!("expected filter");
    };
    assert!(w.finish_picker(filter.run()).is_none());
    assert_eq!(w.picker().unwrap().len(), 1);
    assert!(w.picker_input(Input::Control('v')).is_none());
    assert_eq!(w.active_document_id(), hidden_id);
    assert_eq!(w.pane_count(), 2);
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
    assert!(w.traverse_jumps(true, 1).is_none());
    assert_eq!(w.active_document_id(), active);
}

#[test]
fn queued_picker_enter_cannot_land_behind_a_prompt() {
    let mut w = Workspace::new(crate::document::Document::from_text("line one\nwarning"));
    w.document
        .set_diagnostics(Arc::from([diagnostic(9..16, 1, "warning")]));
    assert!(w.start_diagnostics_picker().is_none());
    let Some(Effect::Picker(filter)) = w.handle(Input::Paste("war".into())) else {
        panic!("expected a filter request");
    };
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.picker().unwrap().acceptance.is_some());
    w.open_prompt(':', 1);
    assert!(w.finish_picker(filter.run()).is_none());
    assert!(w.picker().unwrap().acceptance.is_none());
    assert_eq!(w.cursor_line(), 0);
    assert_eq!(w.prompt().unwrap().prefix, ':');
    // The filter is ready, but the terminal must not drain the prompt's keys.
    for input in [Input::Enter, Input::Control('q')] {
        assert!(!w.picker_accepts_synchronously(&input), "{input:?}");
    }

    w.handle(Input::Control('c'));
    for input in [Input::Enter, Input::Control('q')] {
        assert!(w.picker_accepts_synchronously(&input), "{input:?}");
    }
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.cursor_line(), 1);
}

#[test]
fn diagnostic_target_is_rejected_when_same_revision_publication_replaces_it() {
    let mut w = Workspace::new(crate::document::Document::from_text("issue"));
    w.document
        .set_diagnostics(Arc::from([diagnostic(0..5, 0, "old publication")]));
    assert!(w.start_diagnostics_picker().is_none());
    w.document
        .set_diagnostics(Arc::from([diagnostic(0..5, 0, "new publication")]));
    assert!(w.picker_input(Input::Control('v')).is_none());
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.message, "Diagnostic is no longer current");
}

#[test]
fn pinned_diagnostic_keeps_its_byte_position_and_stale_rows_do_not_replace_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.rs");
    std::fs::write(&path, "line one\nα issue\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.document
        .set_diagnostics(Arc::from([diagnostic(12..17, 1, "original issue")]));
    w.start_diagnostics_picker();
    w.picker_input(Input::Control('q'));
    assert!(w.picker().is_none());
    w.start_diagnostics_picker();
    w.document.set_diagnostics(Arc::from([]));
    w.picker_input(Input::Control('q'));
    assert_eq!(
        w.picker().unwrap().status(),
        Some("No file locations to pin")
    );
    w.picker_input(Input::Control('c'));
    if let Some(Effect::Open(open)) = w.jump_quickfix_edge(false) {
        w.finish_open(open.read(None));
    }
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
}

#[test]
fn keybinding_rows_filter_by_description_without_invoking_the_binding() {
    let mut w = Workspace::new(crate::document::Document::from_text("first\nsecond"));
    w.start_buffer_keymaps();
    let Some(Effect::Picker(filter)) = w.picker_input(Input::Paste("Move down".into())) else {
        panic!("expected filter");
    };
    assert!(w.finish_picker(filter.run()).is_none());
    let picker = w.picker().unwrap();
    let rows = (0..picker.len()).filter_map(|index| picker.keymap(index));
    assert!(
        rows.clone()
            .any(|row| row.mode == "nv" && row.mapping == "Down Arrow" && row.alias.is_empty())
    );
    assert!(
        rows.clone()
            .any(|row| row.mapping == "j" && row.alias.is_empty())
    );
    assert!(
        rows.clone()
            .any(|row| row.mode == "i" && row.mapping == "Down Arrow")
    );
    assert!(w.picker_input(Input::Control('v')).is_none());
    assert_eq!(w.pane_count(), 1);
    assert!(w.picker_input(Input::Enter).is_none());
    assert!(w.picker().is_some());
    assert_eq!(w.cursor_line(), 0);
    assert!(w.message.is_empty());
}
