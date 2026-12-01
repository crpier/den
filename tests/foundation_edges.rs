use den::{
    document::Document,
    editing::{Command, Input},
    workspace::{Effect, Workspace},
};

fn send(w: &mut Workspace, keys: &str) {
    for c in keys.chars() {
        w.handle(if c == '\u{1b}' {
            Input::Escape
        } else {
            Input::Char(c)
        });
    }
}
fn text(w: &Workspace) -> String {
    w.document.snapshot().to_string()
}

#[test]
fn find_counts_till_reverse_and_operator_dot_resolve_at_the_new_location() {
    let mut w = Workspace::new(Document::from_text("  a界x界y界z\r\n  a界m界n界o"));
    send(&mut w, "^2t界");
    assert_eq!(w.cursor_column(), 5);
    send(&mut w, ";");
    assert_eq!(w.cursor_column(), 8);
    send(&mut w, ",");
    assert_eq!(w.cursor_column(), 5); // Repeating till skips the adjacent match.
    send(&mut w, "^d2f界j^.");
    assert_eq!(text(&w), "  y界z\r\n  n界o");
    send(&mut w, "uu");
    assert_eq!(text(&w), "  a界x界y界z\r\n  a界m界n界o");
}

#[test]
fn character_replace_and_line_join_are_grapheme_safe_repeatable_edits() {
    let original = "e\u{301}👩‍💻x\r\n\tworld\r\n\tfin";
    let mut w = Workspace::new(Document::from_text(original));
    send(&mut w, "2r界3J");
    assert_eq!(text(&w), "界界x world fin");
    send(&mut w, "uu");
    assert_eq!(text(&w), original);
}

#[test]
fn indentation_is_detected_and_shared_by_tab_and_line_shifts() {
    let original = "root\n    child\n        grandchild\n    child\nroot";
    let mut w = Workspace::new(Document::from_text(original));
    assert_eq!(w.document.indent_unit(), "    ");
    send(&mut w, "i");
    w.handle(Input::Tab);
    send(&mut w, "\u{1b}u2>>");
    assert_eq!(
        text(&w),
        "    root\n        child\n        grandchild\n    child\nroot"
    );
    send(&mut w, "Vj<");
    assert_eq!(text(&w), original);
    let mut w = Workspace::new(Document::from_text("root\n\tchild\n\t\tgrandchild"));
    assert_eq!(w.document.indent_unit(), "\t");
    send(&mut w, "i");
    w.handle(Input::Tab);
    send(&mut w, "\u{1b}");
    assert!(text(&w).starts_with("\troot"));
}

#[test]
fn new_lines_inherit_whitespace_with_crlf_undo_and_contextual_dot_repeat() {
    let original = "\t first\r\n    second";
    let mut w = Workspace::new(Document::from_text(original));
    send(&mut w, "ox\u{1b}2j.");
    assert_eq!(text(&w), "\t first\r\n\t x\r\n    second\r\n    x");
    send(&mut w, "uu");
    assert_eq!(text(&w), original);
    send(&mut w, "Oy\u{1b}");
    assert_eq!(text(&w), "\t y\r\n\t first\r\n    second");
    send(&mut w, "juA");
    w.handle(Input::Enter);
    send(&mut w, "z\u{1b}");
    assert_eq!(text(&w), "\t first\r\n\t z\r\n    second");
}

#[test]
fn rust_newline_uses_the_detected_unit_only_after_a_structural_brace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo.rs");
    let source = "fn f() {\n    if true { // an opener\n        let s = r#\"{\"#;\n        // {\n        /* { */\n    }\n}\n";
    std::fs::write(&path, source).unwrap();
    for (keys, expected_line) in [
        ("ox\u{1b}", "    x"),
        ("jox\u{1b}", "        x"),
        ("2jox\u{1b}", "        x"),
        ("3jox\u{1b}", "        x"),
        ("4jox\u{1b}", "        x"),
        ("5jox\u{1b}", "    x"),
        ("jOx\u{1b}", "    x"),
    ] {
        let mut w = Workspace::new(Document::open(&path).unwrap());
        send(&mut w, keys);
        let output = text(&w);
        assert_eq!(
            output.lines().find(|line| line.trim() == "x"),
            Some(expected_line),
            "{keys}"
        );
        send(&mut w, "u");
        assert_eq!(text(&w), source);
    }
    let mut w = Workspace::new(Document::open(&path).unwrap());
    send(&mut w, "A");
    w.handle(Input::Enter);
    send(&mut w, "x\u{1b}");
    assert!(text(&w).starts_with("fn f() {\n    x\n"));
}

#[test]
fn python_suite_indentation_distinguishes_headers_from_other_colons() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo.py");
    let source = "def f():\r\n  if ready:  # suite\r\n    pass\r\n  note = 'not a suite:'\r\n  # not a suite:\r\n  table = {\r\n    'key':\r\n      value,\r\n  }\r\n";
    std::fs::write(&path, source).unwrap();
    for (keys, indent) in [("", 2), ("j", 4), ("3j", 2), ("4j", 2), ("6j", 4)] {
        let mut w = Workspace::new(Document::open(&path).unwrap());
        send(&mut w, keys);
        send(&mut w, "ox\u{1b}");
        assert!(
            text(&w).contains(&format!("\r\n{}x\r\n", " ".repeat(indent))),
            "{keys}: {:?}",
            text(&w)
        );
        send(&mut w, "u");
        assert_eq!(text(&w), source);
    }
    std::fs::write(&path, "async def run():").unwrap();
    let mut w = Workspace::new(Document::open(&path).unwrap());
    send(&mut w, "A");
    w.handle(Input::Enter);
    send(&mut w, "pass\u{1b}");
    assert_eq!(text(&w), "async def run():\n    pass");
}

#[test]
fn new_line_falls_back_to_plain_indent_in_large_rust_documents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.rs");
    let source = format!(
        "fn f() {{\n    if true {{\n    }}\n}}\n/*{}*/\n",
        "_".repeat(70 * 1024)
    );
    std::fs::write(&path, source).unwrap();
    let mut w = Workspace::new(Document::open(&path).unwrap());
    send(&mut w, "jox\u{1b}");
    assert!(text(&w).starts_with("fn f() {\n    if true {\n    x\n"));
}

#[test]
fn leader_y_is_a_silent_clipboard_operator_and_does_not_replace_registers() {
    let original = "first\r\n🦀 crab\r\nlast";
    let mut w = Workspace::new(Document::from_text(original));
    send(&mut w, "yiwjl y");
    let Some(Effect::Clipboard { copy: Some(copied) }) = w.handle(Input::Char('$')) else {
        panic!("expected clipboard motion");
    };
    assert_eq!(copied, " crab");
    w.finish_clipboard(Ok(None));
    assert!(w.message.is_empty());
    send(&mut w, "gg2 y");
    let Some(Effect::Clipboard { copy: Some(copied) }) = w.handle(Input::Char('y')) else {
        panic!("expected counted clipboard lines");
    };
    assert_eq!(copied, "first\n🦀 crab\n");
    w.finish_clipboard(Ok(None));
    let Some(Effect::Clipboard {
        copy: Some(register),
    }) = w.execute(Command::CopyClipboard)
    else {
        panic!("expected unnamed register");
    };
    assert_eq!(register, "first");
    w.finish_clipboard(Ok(None));
    assert_eq!(text(&w), original);
    assert_eq!(w.take_usage_delta()["Normal <Space>y$"], 1);
}

#[test]
fn clipboard_paste_is_literal_separate_from_registers_and_canceled_when_stale() {
    let mut w = Workspace::new(Document::from_text("one two\r\n"));
    send(&mut w, "yiw");
    assert!(
        matches!(w.execute(Command::CopyClipboard), Some(Effect::Clipboard { copy: Some(text) }) if text == "one")
    );
    w.finish_clipboard(Ok(None));
    assert!(matches!(
        w.execute(Command::PasteClipboard),
        Some(Effect::Clipboard { copy: None })
    ));
    send(&mut w, "w");
    w.finish_clipboard(Ok(Some("stale".into())));
    assert!(w.message.contains("canceled"));
    assert_eq!(text(&w), "one two\r\n");
    w.execute(Command::PasteClipboard);
    w.finish_clipboard(Ok(Some("(:q!\n".into())));
    assert_eq!(text(&w), "one t(:q!\r\nwo\r\n");
    assert_eq!(w.registers.get(None).unwrap().text(), "one");
    send(&mut w, "u");
    assert_eq!(text(&w), "one two\r\n");
}
