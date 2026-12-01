use den::{
    document::Document,
    editing::{Command, Input, Mode, Motion, Operator, Target},
    workspace::{Effect, Workspace},
};

fn workspace(text: &str) -> Workspace {
    Workspace::new(Document::from_text(text))
}
fn keys(workspace: &mut Workspace, text: &str) {
    for c in text.chars() {
        workspace.handle(if c == '\u{1b}' {
            Input::Escape
        } else {
            Input::Char(c)
        });
    }
}
fn text(workspace: &Workspace) -> String {
    workspace.document.snapshot().to_string()
}

#[test]
fn surround_resolves_motions_and_objects_without_touching_registers() {
    let mut w = workspace("e\u{301}lan first\r\nother row\r\nlet x = \"alpha beta\";");
    keys(&mut w, "yiwys$");
    assert_eq!(
        text(&w),
        "e\u{301}lan first\r\nother row\r\nlet x = \"alpha beta\";"
    );
    keys(&mut w, ")j0.");
    assert_eq!(
        text(&w),
        "(e\u{301}lan first)\r\n(other row)\r\nlet x = \"alpha beta\";"
    );
    keys(&mut w, "uuG0f\"ysi\"]");
    assert_eq!(
        text(&w),
        "e\u{301}lan first\r\nother row\r\nlet x = \"[alpha beta]\";"
    );
    assert_eq!(w.registers.get(None).unwrap().text(), "e\u{301}lan");
    assert_eq!(w.take_usage_delta()["Normal ysi\"{pair}"], 1);
}

#[test]
fn surround_line_targets_keep_indentation_and_line_endings() {
    let mut w = workspace("  one\r\n  two\r\n  three");
    keys(&mut w, "2yss]");
    assert_eq!(text(&w), "  [one\r\n  two]\r\n  three");
    keys(&mut w, "uysj\u{1b}jys$x"); // Cancel, then reject a non-delimiter.
    assert_eq!(text(&w), "  one\r\n  two\r\n  three");
    keys(&mut w, "Gyss}");
    assert_eq!(text(&w), "  one\r\n  two\r\n  {three}");
}

#[test]
fn word_motions_distinguish_words_punctuation_and_unicode_graphemes() {
    let mut w = workspace("e\u{301}lan.foo 👩‍💻 end");
    keys(&mut w, "w");
    assert_eq!(&text(&w)[w.view.cursor..], ".foo 👩‍💻 end");
    keys(&mut w, "w");
    assert_eq!(&text(&w)[w.view.cursor..], "foo 👩‍💻 end");
    keys(&mut w, "e");
    assert_eq!(&text(&w)[w.view.cursor..], "o 👩‍💻 end");
    keys(&mut w, "2w");
    assert_eq!(&text(&w)[w.view.cursor..], "end");
    keys(&mut w, "2b");
    assert_eq!(&text(&w)[w.view.cursor..], "foo 👩‍💻 end");
}

#[test]
fn counts_multiply_before_and_after_operator_and_undo_together() {
    let original = "one two three four five six seven";
    let mut w = workspace(original);
    keys(&mut w, "2d3w");
    assert_eq!(text(&w), "seven");
    keys(&mut w, "u");
    assert_eq!(text(&w), original);
    w.handle(Input::Control('r'));
    assert_eq!(text(&w), "seven");
}

#[test]
fn counted_character_deletion_is_one_grapheme_safe_transaction() {
    let mut w = workspace("e\u{301}👩‍💻界abc");
    keys(&mut w, "3x");
    assert_eq!(text(&w), "abc");
    keys(&mut w, "u");
    assert_eq!(text(&w), "e\u{301}👩‍💻界abc");
    keys(&mut w, "3l2dh");
    assert_eq!(text(&w), "e\u{301}abc");
}

#[test]
fn operator_ranges_include_word_end_but_exclude_word_start() {
    let mut w = workspace("first second third");
    keys(&mut w, "de");
    assert_eq!(text(&w), " second third");
    keys(&mut w, "uwwdb");
    assert_eq!(text(&w), "first third");
    keys(&mut w, "d$");
    assert_eq!(text(&w), "first ");
    keys(&mut w, "d0");
    // Normal cursor is on the space after deleting to EOL.
    assert_eq!(text(&w), " ");
}

#[test]
fn delete_word_at_line_end_keeps_crlf_and_linewise_counts_preserve_style() {
    let mut w = workspace("one\r\ntwo\r\nthree\r\nfour\r\n");
    keys(&mut w, "dw");
    assert_eq!(text(&w), "\r\ntwo\r\nthree\r\nfour\r\n");
    keys(&mut w, "u2dd");
    assert_eq!(text(&w), "three\r\nfour\r\n");
    keys(&mut w, "u2d2d");
    assert_eq!(text(&w), "");
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\r\ntwo\r\nthree\r\nfour\r\n");
}

#[test]
fn vertical_operators_are_linewise_and_counted_g_goes_to_absolute_line() {
    let mut w = workspace("one\ntwo\nthree\nfour");
    keys(&mut w, "3G");
    assert_eq!(w.cursor_line(), 2);
    keys(&mut w, "dk");
    assert_eq!(text(&w), "one\nfour");
    keys(&mut w, "u2ggdG");
    assert_eq!(text(&w), "one\n");
    keys(&mut w, "u3ggd1G");
    assert_eq!(text(&w), "four");
}

#[test]
fn explicit_absolute_operator_counts_are_retained_by_dot() {
    let mut w = workspace("one\ntwo\nthree\nfour\nfive");
    keys(&mut w, "2G1dG");
    assert_eq!(text(&w), "three\nfour\nfive");
    keys(&mut w, "u2Gd3G");
    assert_eq!(text(&w), "one\nfour\nfive");
    keys(&mut w, "3.");
    assert_eq!(text(&w), "one\n");
}

#[test]
fn change_word_and_replacement_are_one_undo_step_and_repeat_semantically() {
    let mut w = workspace("long x longer");
    keys(&mut w, "cwnew\u{1b}");
    assert_eq!(text(&w), "new x longer");
    assert_eq!(w.modal.mode(), Mode::Normal);
    keys(&mut w, "w.");
    assert_eq!(text(&w), "new new longer");
    keys(&mut w, "u");
    assert_eq!(text(&w), "new x longer");
    keys(&mut w, "u");
    assert_eq!(text(&w), "long x longer");
    w.handle(Input::Control('r'));
    assert_eq!(text(&w), "new x longer");
}

#[test]
fn change_line_preserves_newline_and_accepts_empty_replacement() {
    let mut w = workspace("first\r\nsecond\r\nthird");
    keys(&mut w, "2ccok\u{1b}");
    assert_eq!(text(&w), "ok\r\nthird");
    keys(&mut w, "j.");
    assert_eq!(text(&w), "ok\r\nok");
    keys(&mut w, "ucc\u{1b}");
    assert_eq!(text(&w), "ok\r\n");
    keys(&mut w, "u");
    assert_eq!(text(&w), "ok\r\nthird");
}

#[test]
fn dot_recomputes_motion_and_count_overrides_previous_operator_count() {
    let mut w = workspace("a bb ccc dddd eeeee ffffff ggggggg");
    keys(&mut w, "2dw");
    assert_eq!(text(&w), "ccc dddd eeeee ffffff ggggggg");
    keys(&mut w, "3.");
    assert_eq!(text(&w), "ffffff ggggggg");
    keys(&mut w, "u");
    assert_eq!(text(&w), "ccc dddd eeeee ffffff ggggggg");
    keys(&mut w, ".");
    assert_eq!(text(&w), "ffffff ggggggg");
}

#[test]
fn insert_repeat_handles_placement_literal_paste_and_backspace() {
    let mut w = workspace("one two");
    keys(&mut w, "a");
    w.handle(Input::Paste(":q!x".into()));
    w.handle(Input::Backspace);
    w.handle(Input::Escape);
    assert_eq!(text(&w), "o:q!ne two");
    keys(&mut w, "$b.");
    assert_eq!(text(&w), "o:q!ne t:q!wo");
    keys(&mut w, "u");
    assert_eq!(text(&w), "o:q!ne two");
    assert!(!w.should_quit);
}

#[test]
fn open_line_repeat_is_one_transaction_and_never_repeats_save_or_undo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "one\r\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "oadded\u{1b}");
    let Some(Effect::Save {
        request,
        quit_after,
    }) = w.execute(Command::Save)
    else {
        panic!("missing save");
    };
    w.finish_save(request.write(), quit_after);
    keys(&mut w, ".");
    assert_eq!(text(&w), "one\r\nadded\r\nadded\r\n");
    assert_eq!(std::fs::read_to_string(path).unwrap(), "one\r\nadded\r\n");
    keys(&mut w, "u.");
    assert_eq!(text(&w), "one\r\nadded\r\nadded\r\n");
}

#[test]
fn insert_movement_splits_repeat_recording_without_replaying_navigation() {
    let mut w = workspace("abc def");
    keys(&mut w, "iX");
    w.handle(Input::Right);
    keys(&mut w, "Y\u{1b}");
    assert_eq!(text(&w), "XaYbc def");
    keys(&mut w, "w.");
    assert_eq!(text(&w), "XaYbc Ydef");
    assert_eq!(w.modal.mode(), Mode::Normal);
}

#[test]
fn cancellation_and_invalid_operator_suffix_do_not_execute_other_actions() {
    let mut w = workspace("abc def");
    keys(&mut w, "2d\u{1b}x");
    assert_eq!(text(&w), "bc def");
    keys(&mut w, "di");
    assert_eq!(w.modal.mode(), Mode::Normal);
    keys(&mut w, "dgx");
    assert_eq!(text(&w), "bc def");
    keys(&mut w, "x");
    assert_eq!(text(&w), "c def");
}

#[test]
fn empty_insert_noop_delete_and_navigation_do_not_replace_last_change() {
    let mut w = workspace("abc\ndef");
    keys(&mut w, "xhi\u{1b}d0j.");
    assert_eq!(text(&w), "bc\nef");
    keys(&mut w, "ggu");
    assert_eq!(text(&w), "bc\ndef");
}

#[test]
fn insert_save_splits_recipe_and_external_reload_cancels_pending_operator() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "abc def").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "iX");
    let Some(Effect::Save {
        request,
        quit_after,
    }) = w.handle(Input::Control('s'))
    else {
        panic!("missing save");
    };
    w.finish_save(request.write(), quit_after);
    keys(&mut w, "Y\u{1b}w.");
    assert_eq!(text(&w), "XYabc Ydef");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "Xabc def");
    keys(&mut w, "uu");
    assert!(!w.document.is_dirty());
    keys(&mut w, "2d");
    std::fs::write(&path, "external words").unwrap();
    let observation = w.prepare_file_check().unwrap().read();
    w.finish_file_check(observation);
    keys(&mut w, "w");
    assert_eq!(text(&w), "external words");
    assert_eq!(&text(&w)[w.view.cursor..], "words");
}

#[test]
fn adjacent_raw_newline_events_do_not_merge_when_repeated() {
    let mut w = workspace("ab");
    keys(&mut w, "i");
    w.handle(Input::Paste("X\r".into()));
    w.handle(Input::Paste("\nY".into()));
    w.handle(Input::Escape);
    assert_eq!(text(&w), "X\n\nYab");
    keys(&mut w, "G$.");
    assert_eq!(text(&w), "X\n\nYaX\n\nYb");
}

#[test]
fn counted_end_of_line_crosses_lines() {
    let mut w = workspace("one\ntwo\nthree");
    keys(&mut w, "2$");
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(w.view.cursor, 6);
    keys(&mut w, "ggd2$");
    assert_eq!(text(&w), "\nthree");
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\ntwo\nthree");
}

#[test]
fn oversized_counts_are_rejected_and_insert_count_overrides_on_dot() {
    let mut w = workspace("one two three");
    keys(&mut w, "10001");
    assert!(w.message.contains("Count exceeds"));
    assert_eq!(text(&w), "one two three");
    w.handle(Input::Escape);
    keys(&mut w, "2d6000w");
    assert!(w.message.contains("Count exceeds"));
    assert_eq!(text(&w), "one two three");
    keys(&mut w, "2iX\u{1b}3.");
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert_eq!(text(&w), "XXXXXone two three");
    keys(&mut w, "u");
    assert_eq!(text(&w), "XXone two three");
    keys(&mut w, "u");
    assert_eq!(text(&w), "one two three");
}

#[test]
fn oversized_counts_do_not_execute_their_suffixes() {
    for command in [
        "10001dd",
        "10001x",
        "d10001iw",
        "10001dfb",
        "10001gg",
        "10001ysiw)",
        "2ys6000iwx",
        "10001ys2sx",
        "2ys6000iw>",
    ] {
        let mut w = workspace("abcd\nend");
        keys(&mut w, command);
        assert!(
            w.message.contains("Count exceeds"),
            "{command}: {}",
            w.message
        );
        assert_eq!(text(&w), "abcd\nend", "{command}");
        assert_eq!(w.view.cursor, 0, "{command}");
        keys(&mut w, "l");
        assert_eq!(w.view.cursor, 1, "{command} left input pending");
    }
}

#[test]
fn window_count_overflow_never_routes_the_suffix_to_the_editor() {
    for suffix in ['J', 'j'] {
        let mut w = workspace("alpha\nbeta");
        w.handle(Input::Control('w'));
        keys(&mut w, "10001");
        assert!(w.message.contains("Count exceeds"));
        w.handle(Input::Char(suffix));
        assert!(w.message.contains("Count exceeds"));
        assert_eq!(text(&w), "alpha\nbeta");
        assert_eq!(w.view.cursor, 0);
        keys(&mut w, "l");
        assert_eq!(w.view.cursor, 1);
    }
}

#[test]
fn rejected_insert_count_does_not_interpret_the_attempted_body_as_normal_input() {
    for command in [
        "10001i", "10001A", "10001o", "10001cc", "10001C", "10001cw", "2c6000w", "2c6000iw",
        "2c6000c",
    ] {
        let mut w = workspace("abc");
        keys(&mut w, "AX\u{1b}");
        keys(&mut w, command);
        assert!(w.message.contains("Insert canceled"));
        keys(&mut w, "Qxx");
        assert!(w.handle(Input::Control('s')).is_none());
        assert!(!w.should_quit);
        assert_eq!(text(&w), "abcX");
        w.handle(Input::Escape);
        keys(&mut w, "x");
        assert_eq!(text(&w), "abc");
    }
}

#[test]
fn blocked_insert_motion_keeps_count_and_one_undo_group() {
    let mut w = workspace("base");
    keys(&mut w, "3A!");
    w.handle(Input::Right);
    keys(&mut w, "?\u{1b}");
    assert_eq!(text(&w), "base!?!?!?");
    keys(&mut w, "u");
    assert_eq!(text(&w), "base");
}

#[test]
fn replace_accepts_one_pasted_grapheme_and_tab_but_not_multiple_graphemes() {
    let mut w = workspace("abc def");
    keys(&mut w, "2r");
    w.handle(Input::Paste("👩‍💻".into()));
    assert_eq!(text(&w), "👩‍💻👩‍💻c def");
    keys(&mut w, "0u0r");
    w.handle(Input::Paste("e\u{301}".into()));
    assert_eq!(text(&w), "e\u{301}bc def");
    keys(&mut w, "0r");
    w.handle(Input::Tab);
    assert_eq!(text(&w), "\tbc def");
    keys(&mut w, "r");
    w.handle(Input::Paste("two".into()));
    assert!(w.message.contains("one grapheme"));
    assert_eq!(text(&w), "\tbc def");
}

#[test]
fn counted_dot_rejects_changes_without_count_semantics_and_keeps_plain_dot() {
    let mut w = workspace("abc");
    keys(&mut w, "iZ\x1b>p");
    let indented = text(&w);
    let revision = w.document.revision();
    keys(&mut w, "2.");
    assert!(w.message.contains("count does not apply"));
    assert_eq!(text(&w), indented);
    assert_eq!(w.document.revision(), revision);
    keys(&mut w, ".");
    assert_ne!(text(&w), indented);
}

#[test]
fn pasted_replacement_counts_toward_the_macro_text_limit() {
    let mut w = workspace("");
    let grapheme = format!("a{}", "\u{301}".repeat(2047));
    keys(&mut w, "qa");
    for _ in 0..1024 {
        keys(&mut w, "r");
        w.handle(Input::Paste(grapheme.clone()));
    }
    assert_eq!(w.recording_macro(), Some('a'));
    keys(&mut w, "r");
    w.handle(Input::Paste(grapheme));
    assert_eq!(w.recording_macro(), None);
    assert!(!w.document.is_dirty());
}

#[test]
fn unsuccessful_quickfix_shortcut_does_not_leave_replacement_pending() {
    let mut w = workspace("abc");
    keys(&mut w, "r");
    w.handle(Input::Control('q'));
    assert!(w.message.contains("Quickfix is empty"));
    keys(&mut w, "x");
    assert_eq!(text(&w), "bc");
}

#[test]
fn rejected_find_count_keeps_the_previous_repeat_find() {
    let mut w = workspace("a b c tail");
    keys(&mut w, "fb02d6000fc");
    assert!(w.message.contains("Count exceeds"));
    assert_eq!(text(&w), "a b c tail");
    keys(&mut w, "d1;");
    assert_eq!(text(&w), " c tail");
}

#[test]
fn blocked_vertical_operators_do_not_fall_back_to_the_current_line() {
    for command in ["dk", "ck", "Gdj", "Gcj"] {
        let mut w = workspace("alpha\r\nbeta");
        keys(&mut w, command);
        assert_eq!(text(&w), "alpha\r\nbeta");
        assert_eq!(w.modal.mode(), Mode::Normal);
    }
    let mut w = workspace("alpha\r\nbeta");
    keys(&mut w, "2dj");
    assert_eq!(
        text(&w),
        "",
        "a motion that moves before clamping still operates"
    );
}

#[test]
fn word_stops_and_counted_operator_endpoints_preserve_distinct_line_breaks() {
    for command in ["2dw", "d2w", "2d1W"] {
        let mut w = workspace("one two\r\n  three four");
        keys(&mut w, command);
        assert_eq!(text(&w), "\r\n  three four");
    }
    let mut w = workspace("one\r\n\r\n  two");
    keys(&mut w, "w");
    assert_eq!(w.cursor_line(), 1);
    keys(&mut w, "w");
    assert_eq!(w.cursor_line(), 2);
    keys(&mut w, "B");
    assert_eq!(w.cursor_line(), 1);
    keys(&mut w, "dw");
    assert_eq!(text(&w), "one\r\n  two");
    let mut w = workspace("one\r\n\r\n  two\r\n");
    keys(&mut w, "wcwX\u{1b}");
    assert_eq!(text(&w), "one\r\nX\r\n  two\r\n");
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\r\n\r\n  two\r\n");
}

#[test]
fn surround_failure_cancels_immediately_and_standalone_counts_are_not_ignored() {
    let mut w = workspace("alpha beta");
    keys(&mut w, "ysi]");
    assert!(!w.message.is_empty());
    keys(&mut w, "l");
    assert_eq!(w.view.cursor, 1);
    assert_eq!(text(&w), "alpha beta");
    for command in ["2cs)]", "2ds)", "2gs]"] {
        let mut w = workspace("((x))");
        keys(&mut w, "2l");
        keys(&mut w, command);
        assert!(w.message.contains("Counts are not supported"));
        assert_eq!(text(&w), "((x))");
    }
}

#[test]
fn semantic_commands_can_enter_insert_and_repeat_without_frontend_mode_changes() {
    let mut w = workspace("first second");
    w.execute(Command::Operate {
        operator: Operator::Change,
        target: Target::Motion(Motion::WordForward),
        count: 1,
        register: None,
    });
    w.execute(Command::Insert("new".into()));
    w.execute(Command::LeaveInsert);
    w.execute(Command::Move(Motion::WordForward));
    w.execute(Command::Repeat(None));
    assert_eq!(text(&w), "new new");
    assert_eq!(w.modal.mode(), Mode::Normal);
}
