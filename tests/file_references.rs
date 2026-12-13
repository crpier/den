use den::{
    document::{Document, Transaction},
    editing::Input,
    workspace::{Effect, OpenDocument, SavedFilePosition, Workspace},
};
use std::{fs, path::Path};

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut keys = sequence.chars().peekable();
    while let Some(key) = keys.next() {
        let effect = w.handle(if key == '\n' {
            Input::Enter
        } else {
            Input::Char(key)
        });
        if keys.peek().is_none() {
            return effect;
        }
        assert!(effect.is_none(), "unexpected effect before {key}");
    }
    None
}

fn open(effect: Option<Effect>) -> OpenDocument {
    let Some(Effect::Open(request)) = effect else {
        panic!("expected a local file open");
    };
    request
}

fn visit(w: &mut Workspace, sequence: &str) {
    let reply = open(keys(w, sequence)).read(None);
    assert!(reply.is_ok());
    w.finish_open(reply);
}

fn path_is(w: &Workspace, path: &Path) {
    assert_eq!(
        w.document.path(),
        Some(path.canonicalize().unwrap().as_path())
    );
}

#[test]
fn gf_resumes_gf_with_line_overrides_and_both_preserve_unsaved_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.txt");
    let target = dir.path().join("target.txt");
    fs::write(&source, "[target](./target.txt:2:7)").unwrap();
    fs::write(&target, "first\r\n   second\r\nthird").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    let pane = w.active_pane();
    w.restore_file_positions(vec![SavedFilePosition {
        path: target.canonicalize().unwrap().into_os_string(),
        line: 2,
        column: 1,
        timestamp: 0,
    }]);
    keys(&mut w, "A!");
    w.handle(Input::Escape);
    keys(&mut w, "08l");
    let origin = w.view.cursor;
    visit(&mut w, "gf");
    path_is(&w, &target);
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 1));
    w.handle(Input::Control('o'));
    path_is(&w, &source);
    assert_eq!(w.view.cursor, origin);
    assert!(w.document.is_dirty());
    w.handle(Input::Control('i'));
    path_is(&w, &target);
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 1));
    w.handle(Input::Control('o'));
    visit(&mut w, "gF");
    path_is(&w, &target);
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 6));
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.pane_count(), 1);
    assert_eq!(
        fs::read_to_string(source).unwrap(),
        "[target](./target.txt:2:7)"
    );
}

#[test]
fn gf_columns_use_display_cells_and_report_clamping() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.txt");
    let source = dir.path().join("source.txt");
    fs::write(&target, "first\n界a\tb").unwrap();
    for (location, column, clamped) in [
        ("2:3", 2, false),
        ("2:2", 0, true),
        ("2:5:", 4, false),
        ("2:30", 4, true),
        ("10:3", 2, true),
    ] {
        fs::write(&source, format!("target.txt:{location}")).unwrap();
        let mut w = Workspace::open(&source).unwrap();
        visit(&mut w, "gF");
        assert_eq!((w.cursor_line(), w.cursor_column()), (1, column));
        assert_eq!(w.message.contains("clamped"), clamped, "{location}");
    }
}

#[test]
fn gf_rejects_malformed_columns_without_jumping_but_allows_a_diagnostic_colon() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.txt");
    let source = dir.path().join("source.txt");
    fs::write(&target, "first\nsecond").unwrap();
    for suffix in ["-5", "zero", "0", ":5", "5bad"] {
        fs::write(&source, format!("target.txt:2:{suffix}")).unwrap();
        let mut w = Workspace::open(&source).unwrap();
        assert!(keys(&mut w, "gF").is_none());
        path_is(&w, &source);
        assert_eq!(w.view.cursor, 0);
        assert_eq!(w.message, "Invalid file reference column", "{suffix}");
    }
    for reference in ["target.txt:2: diagnostic", "target.txt line 2: diagnostic"] {
        fs::write(&source, reference).unwrap();
        let mut w = Workspace::open(&source).unwrap();
        visit(&mut w, "gF");
        path_is(&w, &target);
        assert_eq!((w.cursor_line(), w.cursor_column()), (1, 0));
    }
}

#[test]
fn recognizes_local_path_and_line_notations() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("é file.txt");
    let source = dir.path().join("source.txt");
    fs::write(&target, "first\nsecond\nlast").unwrap();
    let escaped = target.to_str().unwrap().replace(' ', "\\ ");
    for (reference, row) in [
        ("`é\\ file.txt:2`".into(), 1),
        ("é\\ file.txt : 2".into(), 1),
        ("é\\ file.txt @ 2".into(), 1),
        ("é\\ file.txt (2)".into(), 1),
        ("é\\ file.txt 2".into(), 1),
        ("é\\ file.txt line 2".into(), 1),
        ("é\\ file.txt, rest of the sentence".into(), 0),
        (format!("{escaped}:100"), 2),
    ] {
        fs::write(&source, format!("  {reference}\n")).unwrap();
        let mut w = Workspace::open(&source).unwrap();
        visit(&mut w, "gF");
        path_is(&w, &target);
        assert_eq!(
            (w.cursor_line(), w.cursor_column()),
            (row, 0),
            "{reference}"
        );
    }
}

#[test]
fn tries_working_directory_when_buffer_relative_path_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.txt");
    fs::write(&source, "./Cargo.toml").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    visit(&mut w, "gf");
    path_is(
        &w,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
    );
}

#[test]
fn rejects_unsupported_paths_without_opening_and_failed_reads_do_not_jump() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.txt");
    fs::create_dir(dir.path().join("folder")).unwrap();
    fs::write(dir.path().join("invalid.txt"), [0xff]).unwrap();
    for (text, prefix) in [
        ("https://user@host/Cargo.toml", "20l"),
        ("file:///tmp/Cargo.toml", ""),
        ("source.txt:0", ""),
        ("source.txt:1:0", ""),
        ("source.txt:1:999999999999999999999999", ""),
        ("source.txt:999999999999999999999999999", ""),
        ("   ", ""),
    ] {
        fs::write(&source, text).unwrap();
        let mut w = Workspace::open(&source).unwrap();
        keys(&mut w, prefix);
        assert!(keys(&mut w, "gF").is_none(), "{text}");
        assert!(!w.message.is_empty(), "{text}");
        path_is(&w, &source);
    }
    fs::write(&source, "./Cargo.toml").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    assert!(keys(&mut w, "2gf").is_none());
    assert!(w.message.contains("count"));
    for text in ["./missing.txt", "./folder", "./invalid.txt"] {
        fs::write(&source, text).unwrap();
        let mut w = Workspace::open(&source).unwrap();
        let reply = open(keys(&mut w, "gf")).read(None);
        assert!(!reply.is_ok(), "{text}");
        w.finish_open(reply);
        path_is(&w, &source);
        assert_eq!(w.view.cursor, 0);
        assert!(w.message.contains("Cannot open document"));
        assert!(!dir.path().join("missing.txt").exists());
    }
}

#[test]
fn rendered_link_opens_dirty_markdown_in_reader_and_returns() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.md");
    let target = dir.path().join("other file.md");
    fs::write(
        &source,
        "# Source\n\nRead [**these** notes](other%20file.md) now.",
    )
    .unwrap();
    fs::write(&target, "# Destination\n\nSaved text.").unwrap();
    let mut w = Workspace::open(&target).unwrap();
    keys(&mut w, "ciwDirty");
    w.handle(Input::Escape);
    visit(&mut w, &format!(":e {}\n", source.display()));
    visit(&mut w, "gm");
    let origin = w.active_document_id();
    keys(&mut w, "3G6l");
    visit(&mut w, "gf");
    assert_eq!(
        w.document.snapshot().to_string(),
        "Dirty Destination\n\nSaved text."
    );
    assert!(w.document.path().is_none());
    assert!(keys(&mut w, "x").is_none());
    assert!(w.message.contains("Rendered Markdown is read-only"));
    assert!(w.handle(Input::Control('o')).is_none());
    assert_eq!(w.active_document_id(), origin);
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 6));
    visit(&mut w, "gF");
    assert!(keys(&mut w, "gm").is_none());
    path_is(&w, &target);
    assert!(w.document.is_dirty());
}

#[test]
fn pending_follow_owns_input_and_drops_canceled_or_stale_replies() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target.txt");
    let source = dir.path().join("source.txt");
    fs::write(&source, "target.txt:2").unwrap();
    fs::write(&target, "first\nsecond").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    let canceled = open(keys(&mut w, "gF")).read(None);
    assert!(w.command_opening());
    assert!(w.guarded_open_reply(&canceled));
    assert!(keys(&mut w, "x").is_none());
    assert!(!w.document.is_dirty());
    w.handle(Input::Escape);
    assert!(!w.command_opening());
    let stale = open(keys(&mut w, "gf")).read(None);
    w.finish_open(canceled);
    assert!(w.command_opening());
    w.document
        .apply(Transaction::replace(0..1, "T"), 0, 0)
        .unwrap();
    w.finish_open(stale);
    path_is(&w, &source);
    assert_eq!(w.document.snapshot().to_string(), "Target.txt:2");
    assert!(w.message.contains("source changed"));
}

#[test]
fn keymaps_discover_both_file_commands_but_prompts_do_not_open_references() {
    let mut w = Workspace::new(Document::from_text("Cargo.toml"));
    assert!(keys(&mut w, "sk").is_none());
    let picker = w.picker().unwrap();
    let rows = (0..picker.len()).filter_map(|i| picker.keymap(i));
    let follows: Vec<_> = rows
        .filter(|row| matches!(row.mapping, "gf" | "gF"))
        .map(|row| (row.context.label(), row.mode, row.mapping))
        .collect();
    assert_eq!(follows.len(), 2);
    assert!(follows.contains(&("File buffer", "n", "gf")));
    assert!(follows.contains(&("File buffer", "n", "gF")));
    w.handle(Input::Control('c'));
    keys(&mut w, ":Cargo.toml");
    w.handle(Input::Escape);
    assert!(keys(&mut w, "0gf").is_none());
    assert_eq!(w.prompt().unwrap().text, "Cargo.toml");
}
