use den::{
    document::Document,
    editing::registers::{RegisterKind, RegisterName, RegisterValue},
    editing::{Command, Input, Mode, Operator, Target},
    workspace::{Effect, Workspace},
};

fn workspace(text: &str) -> Workspace {
    Workspace::new(Document::from_text(text))
}
fn keys(w: &mut Workspace, text: &str) {
    for c in text.chars() {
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
fn name(c: char) -> Option<RegisterName> {
    Some(RegisterName::parse(c).unwrap())
}
fn register(w: &Workspace, c: char) -> (&str, RegisterKind) {
    let value = w.registers.get(name(c)).unwrap();
    (value.text(), value.kind())
}
fn seed(w: &mut Workspace, c: char, text: &str, kind: RegisterKind) {
    w.registers
        .write(name(c), RegisterValue::new(text, kind), true);
}

#[test]
fn explicit_clipboard_delete_copies_once_and_leaves_local_registers_alone() {
    let mut w = workspace("one two three");
    keys(&mut w, "yiw\"+d");
    let Some(Effect::Clipboard { copy: Some(copy) }) = w.handle(Input::Char('w')) else {
        panic!("expected explicit clipboard write");
    };
    assert_eq!(copy, "one ");
    assert_eq!(text(&w), "two three");
    assert_eq!(register(&w, '"').0, "one");
    assert!(w.registers.get(name('+')).is_none());
    w.finish_clipboard(Ok(None));

    assert!(w.handle(Input::Char('.')).is_none());
    assert_eq!(text(&w), "three");
    assert_eq!(register(&w, '"').0, "one");
    keys(&mut w, "\"+p");
    assert_eq!(text(&w), "three");
    assert!(
        w.message
            .contains("Terminal clipboard reads are unavailable")
    );
}

#[test]
fn visual_clipboard_yank_cannot_overwrite_a_macro_without_its_mode_transition() {
    let mut w = workspace("alpha");
    keys(&mut w, "qai#\x1bqu0qavl\"+");
    assert!(
        matches!(w.handle(Input::Char('y')), Some(Effect::Clipboard {copy: Some(ref text)}) if text == "al")
    );
    assert_eq!(w.recording_macro(), None);
    assert!(w.message.contains("Recording a stopped"));
    assert!(w.message.contains("previous a kept"));
    w.finish_clipboard(Ok(None));
    keys(&mut w, "x");
    keys(&mut w, "u0@a");
    assert_eq!(text(&w), "#alpha");
}

#[test]
fn failed_cut_is_recoverable_locally_and_retry_does_not_repeat_the_edit() {
    let mut w = workspace("first\nsecond\n");
    keys(&mut w, "yiw\"+dd");
    w.finish_clipboard(Err(std::io::Error::other("write failed")));
    assert!(w.message.contains(":putcut") && w.message.contains(":retrycut"));
    keys(&mut w, "yiw:retrycut");
    let Some(Effect::Clipboard { copy: Some(copy) }) = w.handle(Input::Enter) else {
        panic!("retry");
    };
    assert_eq!(copy, "first\n");
    assert_eq!(text(&w), "second\n");
    w.finish_clipboard(Ok(None));
    keys(&mut w, ":putcut");
    w.handle(Input::Enter);
    assert_eq!(text(&w), "second\nfirst\n");
    assert_eq!(register(&w, '"').0, "second");
    assert!(w.registers.get(name('1')).is_none());
}

#[test]
fn oversized_copy_exports_the_original_snapshot_and_does_not_flash() {
    let original = format!("{}\n", "x".repeat(65_536));
    let mut w = workspace(&original);
    keys(&mut w, " yy");
    assert!(w.message.contains(":copyfile PATH"));
    assert!(w.yank_deadline().is_none());
    keys(&mut w, "x:copyfile new file.txt");
    let Some(Effect::ExportCopy { path, text }) = w.handle(Input::Enter) else {
        panic!("export");
    };
    assert_eq!(path, std::path::Path::new("new file.txt"));
    assert_eq!(&*text, original);
    w.finish_clipboard(Err(std::io::Error::other("exists")));
    assert!(matches!(
        w.execute(Command::ExportCopy("retry".into())),
        Some(Effect::ExportCopy { .. })
    ));
    w.finish_clipboard(Ok(None));
    assert!(w.execute(Command::ExportCopy("again".into())).is_none());
}

#[test]
fn oversized_clipboard_cuts_do_not_edit_or_enter_insert() {
    for command in ["\"+dd", "\"+cc", "V\"+d", "V\"+c"] {
        let original = format!("{}\nlast", "x".repeat(65_536));
        let mut w = workspace(&original);
        keys(&mut w, command);
        assert_eq!(text(&w), original);
        assert_ne!(w.modal.mode(), Mode::Insert);
        assert!(w.message.contains("exceeds 64 KiB"));
    }

    let original = vec!["x".repeat(4096); 17].join("\n");
    let mut w = workspace(&original);
    w.handle(Input::Control('v'));
    keys(&mut w, "16j$\"+c");
    assert_eq!(text(&w), original);
    assert_eq!(
        w.modal.mode(),
        Mode::Visual(den::editing::selection::SelectionKind::Blockwise)
    );
    assert!(w.message.contains("exceeds 64 KiB"));
}

#[test]
fn clipboard_paste_is_canceled_by_transient_context_and_does_not_consume_operator() {
    for inputs in [
        vec![Input::Escape],
        vec![Input::Control('c')],
        vec![Input::Char('l'), Input::Char('h')],
        vec![Input::Char('i'), Input::Escape],
        vec![Input::Char('d')],
    ] {
        let mut w = workspace("abc def");
        assert!(matches!(
            w.execute(Command::PasteClipboard),
            Some(Effect::Clipboard { copy: None })
        ));
        let deleting = inputs == [Input::Char('d')];
        for input in inputs {
            w.handle(input);
        }
        w.finish_clipboard(Ok(Some("LATE".into())));
        assert_eq!(text(&w), "abc def");
        if deleting {
            keys(&mut w, "w");
            assert_eq!(text(&w), "def");
        }
    }
    let mut w = workspace("abc def");
    assert!(w.execute(Command::PasteClipboard).is_some());
    keys(&mut w, "\"+dw");
    assert_eq!(text(&w), "abc def");
    assert!(w.message.contains("already in progress"));
}

#[test]
fn yank_is_not_a_document_edit_and_does_not_move_the_cursor() {
    let mut w = workspace("one two three\nfour five");
    let revision = w.document.revision();
    keys(&mut w, "wyw");
    assert_eq!(w.view.cursor, 4);
    assert_eq!(register(&w, '"'), ("two ", RegisterKind::Characterwise));
    assert_eq!(register(&w, '0'), register(&w, '"'));
    assert_eq!(w.document.revision(), revision);
    assert!(!w.document.is_dirty());
    assert_eq!(w.document.undo(), None);
    keys(&mut w, "y$");
    assert_eq!(register(&w, '"').0, "two three");
    keys(&mut w, "yj");
    assert_eq!(
        register(&w, '"'),
        ("one two three\nfour five\n", RegisterKind::Linewise)
    );
    assert_eq!(w.view.cursor, 4);
}

#[test]
fn linewise_yank_counts_multiply_and_final_line_gains_a_logical_terminator() {
    let mut w = workspace("one\r\ntwo\r\nthree\r\nfour");
    keys(&mut w, "2y2y");
    assert_eq!(
        register(&w, '"'),
        ("one\ntwo\nthree\nfour\n", RegisterKind::Linewise)
    );
    keys(&mut w, "Gyy");
    assert_eq!(register(&w, '0'), ("four\n", RegisterKind::Linewise));
    assert_eq!(text(&w), "one\r\ntwo\r\nthree\r\nfour");
}

#[test]
fn characterwise_put_before_after_and_counts_are_grapheme_safe() {
    let mut w = workspace("e\u{301}👩‍💻界");
    keys(&mut w, "ylp");
    assert_eq!(text(&w), "e\u{301}e\u{301}👩‍💻界");
    assert_eq!(w.view.cursor, "e\u{301}".len());
    keys(&mut w, "2P");
    assert_eq!(text(&w), "e\u{301}e\u{301}e\u{301}e\u{301}👩‍💻界");
    keys(&mut w, "u");
    assert_eq!(text(&w), "e\u{301}e\u{301}👩‍💻界");
    w.handle(Input::Control('r'));
    assert_eq!(text(&w), "e\u{301}e\u{301}e\u{301}e\u{301}👩‍💻界");
}

#[test]
fn counted_linewise_put_is_one_transaction_and_uses_destination_newlines() {
    let mut w = workspace("one\r\ntwo\r\n");
    keys(&mut w, "yy2p");
    assert_eq!(text(&w), "one\r\none\r\none\r\ntwo\r\n");
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(w.view.cursor, 5);
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\r\ntwo\r\n");
    assert_eq!(register(&w, '0').0, "one\n");
    keys(&mut w, "P");
    assert_eq!(text(&w), "one\r\none\r\ntwo\r\n");
    assert_eq!(w.cursor_line(), 0);
}

#[test]
fn linewise_put_handles_unterminated_and_empty_documents_and_editable_eof() {
    for (initial, commands, expected) in [
        ("last", "yyp", "last\nlast\n"),
        ("last", "yyP", "last\nlast"),
        ("", "yyp", "\n"),
        ("a\n", "GyyP", "a\n\n"),
        ("a\n", "Gyyp", "a\n\n\n"),
    ] {
        let mut w = workspace(initial);
        keys(&mut w, commands);
        assert_eq!(text(&w), expected, "{initial:?}: {commands}");
        keys(&mut w, "u");
        assert_eq!(text(&w), initial);
    }
}

#[test]
fn deletes_and_changes_fill_registers_but_insert_backspace_and_delete_do_not() {
    let mut w = workspace("one two\nthree\nfour");
    keys(&mut w, "dw");
    assert_eq!(register(&w, '-'), ("one ", RegisterKind::Characterwise));
    assert_eq!(register(&w, '"'), register(&w, '-'));
    keys(&mut w, "ccnew\u{1b}");
    assert_eq!(register(&w, '1'), ("two\n", RegisterKind::Linewise));
    keys(&mut w, "dd");
    assert_eq!(register(&w, '1'), ("new\n", RegisterKind::Linewise));
    assert_eq!(register(&w, '2'), ("two\n", RegisterKind::Linewise));
    let unnamed = w.registers.get(None).unwrap().clone();
    keys(&mut w, "iX");
    w.handle(Input::Backspace);
    w.handle(Input::Delete);
    w.handle(Input::Escape);
    assert_eq!(w.registers.get(None), Some(&unnamed));
    keys(&mut w, "u");
    assert_eq!(w.registers.get(None), Some(&unnamed));
}

#[test]
fn numbered_delete_history_retains_nine_entries_and_yank_zero_survives() {
    let mut w = workspace("0\n1\n2\n3\n4\n5\n6\n7\n8\n9\nend");
    keys(&mut w, "yy");
    for _ in 0..10 {
        keys(&mut w, "dd");
    }
    assert_eq!(register(&w, '0').0, "0\n");
    assert_eq!(register(&w, '1').0, "9\n");
    assert_eq!(register(&w, '9').0, "1\n");
    keys(&mut w, "\"0P");
    assert_eq!(text(&w), "0\nend");
}

#[test]
fn named_register_prefixes_are_one_shot_and_uppercase_appends() {
    let mut w = workspace("one two three");
    keys(&mut w, "\"ayw");
    assert_eq!(register(&w, 'a').0, "one ");
    keys(&mut w, "w\"Ayw");
    assert_eq!(register(&w, 'a').0, "one two ");
    assert_eq!(register(&w, '"').0, "one two ");
    keys(&mut w, "w\"bx");
    assert_eq!(register(&w, 'b').0, "t");
    keys(&mut w, "x");
    assert_eq!(register(&w, 'b').0, "t");
    assert_eq!(register(&w, '-').0, "h");
    keys(&mut w, "\"aP");
    assert_eq!(text(&w), "one two one two ree");
    assert_eq!(register(&w, 'a').0, "one two ");
}

#[test]
fn appending_mixed_register_shapes_adopts_the_appended_shape() {
    let mut w = workspace("");
    seed(&mut w, 'a', "ab", RegisterKind::Characterwise);
    seed(&mut w, 'A', "cd", RegisterKind::Linewise);
    assert_eq!(register(&w, 'a'), ("abcd\n", RegisterKind::Linewise));
    seed(&mut w, 'A', "ef", RegisterKind::Characterwise);
    assert_eq!(register(&w, 'a'), ("abcd\nef", RegisterKind::Characterwise));
}

#[test]
fn explicitly_named_yanks_and_deletes_leave_automatic_history_slots_alone() {
    let mut w = workspace("one two\nthree");
    keys(&mut w, "yy\"ayy\"bdd");
    assert_eq!(register(&w, '0').0, "one two\n");
    assert!(w.registers.get(name('1')).is_none());
    assert_eq!(register(&w, 'b').0, "one two\n");
    keys(&mut w, "\"cx");
    assert!(w.registers.get(name('-')).is_none());
    assert_eq!(register(&w, 'c').0, "t");
}

#[test]
fn black_hole_never_overwrites_text_registers_and_still_repeats_the_edit() {
    let mut w = workspace("one two three");
    keys(&mut w, "yw\"_dw.");
    assert_eq!(text(&w), "three");
    assert_eq!(register(&w, '"').0, "one ");
    assert_eq!(register(&w, '0').0, "one ");
    assert!(w.registers.get(name('-')).is_none());
    keys(&mut w, "\"_p");
    assert_eq!(text(&w), "three");
    assert!(w.message.contains("empty"));
}

#[test]
fn put_dot_resolves_the_current_register_value_and_count_overrides() {
    let mut w = workspace("ab cd");
    keys(&mut w, "ylp");
    assert_eq!(text(&w), "aab cd");
    keys(&mut w, "wye2.");
    assert_eq!(text(&w), "aab ccdcdd");
    keys(&mut w, "u");
    assert_eq!(text(&w), "aab cd");
    keys(&mut w, ".");
    assert_eq!(text(&w), "aab ccdcdd");
}

#[test]
fn dot_retains_named_put_source_and_yank_does_not_replace_repeat_recipe() {
    let mut w = workspace("one two");
    keys(&mut w, "\"ayl\"ap");
    assert_eq!(text(&w), "oone two");
    keys(&mut w, "wyw.");
    assert_eq!(text(&w), "oone towo");
    assert_eq!(register(&w, '"').0, "two");
    assert_eq!(register(&w, 'a').0, "o");
}

#[test]
fn named_change_and_inserted_replacement_are_one_undo_step_and_repeat() {
    let mut w = workspace("long x longer");
    keys(&mut w, "\"acwnew\u{1b}w.");
    assert_eq!(text(&w), "new new longer");
    assert_eq!(register(&w, 'a').0, "x");
    keys(&mut w, "u");
    assert_eq!(text(&w), "new x longer");
    assert_eq!(register(&w, 'a').0, "x");
    keys(&mut w, "\"aP");
    assert_eq!(text(&w), "new xx longer");
}

#[test]
fn multiline_characterwise_put_normalizes_crlf_and_places_cursor_at_first_insertion() {
    let mut w = workspace("ab\r\n");
    seed(&mut w, 'a', "X\n👩‍💻", RegisterKind::Characterwise);
    keys(&mut w, "\"ap");
    assert_eq!(text(&w), "aX\r\n👩‍💻b\r\n");
    assert_eq!(w.view.cursor, 1);
    keys(&mut w, "u");
    assert_eq!(text(&w), "ab\r\n");
}

#[test]
fn put_with_combining_text_keeps_cursor_on_a_document_grapheme_boundary() {
    let mut w = workspace("ab");
    seed(&mut w, 'a', "\u{301}", RegisterKind::Characterwise);
    keys(&mut w, "\"ap");
    assert_eq!(text(&w), "a\u{301}b");
    assert_eq!(w.view.cursor, 0);
    keys(&mut w, "u");
    assert_eq!(text(&w), "ab");
}

#[test]
fn cancelled_or_invalid_register_prefix_does_not_leak() {
    let mut w = workspace("one two");
    keys(&mut w, "\"a\u{1b}yw");
    assert!(w.registers.get(name('a')).is_none());
    keys(&mut w, "\"a2d\u{1b}x");
    assert!(w.registers.get(name('a')).is_none());
    assert_eq!(register(&w, '-').0, "o");
    keys(&mut w, "\"*");
    assert!(w.message.contains("Unsupported register"));
    assert_eq!(w.modal.mode(), Mode::Normal);
    keys(&mut w, "\"awx");
    assert!(w.registers.get(name('a')).is_none());
    assert_eq!(register(&w, '-').0, "t");
}

#[test]
fn empty_put_and_noop_delete_leave_history_and_last_repeat_intact() {
    let mut w = workspace("ab");
    keys(&mut w, "p");
    assert!(w.message.contains("empty"));
    assert_eq!(w.document.undo(), None);
    keys(&mut w, "x\"zpd0.");
    assert_eq!(text(&w), "");
    assert_eq!(register(&w, '-').0, "b");
    keys(&mut w, "x");
    assert_eq!(register(&w, '-').0, "b");
}

#[test]
fn counted_put_is_bounded_before_allocating_expanded_payload() {
    let mut w = workspace("safe");
    seed(&mut w, 'a', &"x".repeat(8192), RegisterKind::Characterwise);
    keys(&mut w, "\"a10000p");
    assert!(w.message.contains("64 MiB"));
    assert_eq!(text(&w), "safe");
    assert_eq!(w.document.undo(), None);
    assert!(!w.document.is_dirty());
}

#[test]
fn frontend_independent_register_commands_work_and_put_does_not_touch_registers() {
    let mut w = workspace("one\ntwo");
    w.execute(Command::Operate {
        operator: Operator::Yank,
        target: Target::Lines,
        count: 1,
        register: name('a'),
    });
    let value = w.registers.get(name('a')).unwrap().clone();
    w.execute(Command::Put {
        before: false,
        leave_after: false,
        count: 2,
        register: name('a'),
    });
    assert_eq!(text(&w), "one\none\none\ntwo");
    assert_eq!(w.registers.get(None), Some(&value));
    assert_eq!(w.registers.get(name('a')), Some(&value));
}
