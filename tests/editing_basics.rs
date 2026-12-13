use den::{
    document::Document,
    editing::{
        Command, Input, Mode, Motion,
        registers::{RegisterKind, RegisterName},
        selection::SelectionKind,
    },
    workspace::{Effect, Workspace},
};

fn workspace(text: &str) -> Workspace {
    Workspace::new(Document::from_text(text))
}
fn keys(w: &mut Workspace, keys: &str) {
    for c in keys.chars() {
        w.handle(match c {
            '\u{1b}' => Input::Escape,
            '\u{16}' => Input::Control('v'),
            '\u{01}' => Input::Control('a'),
            '\u{18}' => Input::Control('x'),
            '\n' => Input::Enter,
            _ => Input::Char(c),
        });
    }
}
fn text(w: &Workspace) -> String {
    w.document.snapshot().to_string()
}
fn register(w: &Workspace, name: char) -> (&str, RegisterKind) {
    let value = w.registers.get(RegisterName::parse(name)).unwrap();
    (value.text(), value.kind())
}
fn save(w: &mut Workspace) {
    let Some(Effect::Save {
        request,
        quit_after,
    }) = w.handle(Input::Control('s'))
    else {
        panic!("save request missing");
    };
    w.finish_save(request.write(), quit_after);
}

#[test]
fn shortcut_tip_follows_every_successful_backward_delete() {
    let mut w = workspace("a👩‍💻界b");
    for sequence in ["hx", "hx", "dh", "dh", "hx"] {
        keys(&mut w, &format!("${sequence}"));
        assert_eq!(text(&w), "a👩‍💻b");
        assert_eq!(register(&w, '"'), ("界", RegisterKind::Characterwise));
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: X deletes the character to your left")
        );
        assert!(w.message.is_empty());
        assert_eq!(w.take_shortcut_tip(), None);
        keys(&mut w, "u");
        assert_eq!(w.take_shortcut_tip(), None);
    }
}

#[test]
fn shortcut_tip_ignores_blocked_moves_interrupted_sequences_and_replay() {
    let mut w = workspace("abc");
    for _ in 0..3 {
        keys(&mut w, "0hxu0dh$h\x1bxu$Xu");
        assert_eq!(w.take_shortcut_tip(), None);
    }
    keys(&mut w, "$qa");
    w.execute(Command::Move(Motion::Left));
    w.execute(Command::Delete);
    keys(&mut w, "qu");
    for _ in 0..3 {
        keys(&mut w, "$@a");
        assert_eq!(w.take_shortcut_tip(), None);
        keys(&mut w, "u");
    }
    keys(&mut w, "$hx");
    assert_eq!(
        w.take_shortcut_tip(),
        Some("Tip: X deletes the character to your left")
    );
}

#[test]
fn numeric_edits_keep_padding_and_repeat_and_visual_progressions_skip_empty_rows() {
    let mut w = workspace("item 009\r\n  0x10\r\n  -2\r\n");
    keys(&mut w, "2\x01j\x18j.");
    assert_eq!(text(&w), "item 011\r\n  0x0f\r\n  -3\r\n");
    keys(&mut w, "uuu");
    assert_eq!(text(&w), "item 009\r\n  0x10\r\n  -2\r\n");

    let original = "  01, 7\r\n  none\r\n  01, 7\r\n  01, 7";
    let mut w = workspace(original);
    keys(&mut w, "V3j2g\x01");
    assert_eq!(text(&w), "  03, 7\r\n  none\r\n  05, 7\r\n  07, 7");
    keys(&mut w, "u");
    assert_eq!(text(&w), original);
    keys(&mut w, "gg2l\x163jlg\x18");
    assert_eq!(text(&w), "  00, 7\r\n  none\r\n  -01, 7\r\n  -02, 7");
    keys(&mut w, "uggV3j\x01");
    assert_eq!(text(&w), "  02, 7\r\n  none\r\n  02, 7\r\n  02, 7");
}

#[test]
fn bracket_motion_handles_nesting_and_inclusive_operator_ranges() {
    let original = "前(a\r\n   (b)c)後\r\n  tail\r\nend";
    let mut w = workspace(original);
    keys(&mut w, "%");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 7));
    keys(&mut w, "%d%");
    assert_eq!(text(&w), "前後\r\n  tail\r\nend");
    assert_eq!(
        register(&w, '"'),
        ("(a\n   (b)c)", RegisterKind::Characterwise)
    );
    keys(&mut w, "u75%");
    assert_eq!(text(&w), original);
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 2));
    keys(&mut w, "d%");
    assert_eq!(text(&w), original, "an unmatched operator must not edit");
}

#[test]
fn visual_join_uses_all_selected_lines_and_dot_repeats_the_line_count() {
    let original = "one\r\n  two\r\n\tthree\r\nfour\r\nfive\r\nsix\r\n";
    let mut w = workspace(original);
    keys(&mut w, "2jV2kgJ");
    assert_eq!(text(&w), "one  two\tthree\r\nfour\r\nfive\r\nsix\r\n");
    assert_eq!(w.modal.mode(), Mode::Normal);
    keys(&mut w, "j.");
    assert_eq!(text(&w), "one  two\tthree\r\nfourfivesix\r\n");
    keys(&mut w, "uuggV2jJ");
    assert_eq!(text(&w), "one two three\r\nfour\r\nfive\r\nsix\r\n");
}

#[test]
fn put_and_advance_respects_register_kind() {
    let mut w = workspace("界ab\r\n  next\r\nlast");
    keys(&mut w, "yllgp");
    assert_eq!(text(&w), "界a界b\r\n  next\r\nlast");
    assert_eq!(w.cursor_column(), 5);
    keys(&mut w, "gP");
    assert_eq!(text(&w), "界a界界b\r\n  next\r\nlast");
    assert_eq!(w.cursor_column(), 7);
    keys(&mut w, "yygp");
    assert_eq!(text(&w), "界a界界b\r\n界a界界b\r\n  next\r\nlast");
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 2));

    let mut w = workspace("xxABCyy!\nxxDEFyy!\nend");
    keys(&mut w, "2l\x16j2ly$hgp");
    assert_eq!(text(&w), "xxABCyyABC!\nxxDEFyyDEF!\nend");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 10));
}

#[test]
fn nonblank_motions_honor_counts_and_operator_ranges() {
    let mut w = workspace("  first  \r\n\t界  \r\n    last\r\n");
    keys(&mut w, "2g_");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
    keys(&mut w, "2_-");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
    keys(&mut w, "-2+");
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 4));
    keys(&mut w, "gg^dg_");
    assert_eq!(text(&w), "    \r\n\t界  \r\n    last\r\n");
    assert_eq!(register(&w, '"'), ("first", RegisterKind::Characterwise));
    keys(&mut w, "ud2_");
    assert_eq!(text(&w), "    last\r\n");
    assert_eq!(
        register(&w, '"'),
        ("  first  \n\t界  \n", RegisterKind::Linewise)
    );
}

#[test]
fn backward_word_ends_distinguish_words_and_words_with_punctuation() {
    let mut w = workspace("old foo.bar baz\r\n\r\n次");
    keys(&mut w, "$ge");
    assert_eq!(w.cursor_column(), 10);
    keys(&mut w, "ge");
    assert_eq!(w.cursor_column(), 7);
    keys(&mut w, "$2gE");
    assert_eq!(w.cursor_column(), 2);
    keys(&mut w, "Gge");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 0));
    keys(&mut w, "ggfbdge");
    assert_eq!(text(&w), "old fooar baz\r\n\r\n次");
    assert_eq!(register(&w, '"'), (".b", RegisterKind::Characterwise));
    keys(&mut w, "gg0dge");
    assert_eq!(text(&w), "old fooar baz\r\n\r\n次");
}

#[test]
fn backward_delete_and_literal_join_are_repeatable_edits() {
    let original = "a👩‍💻界z\r\nnext";
    let mut w = workspace(original);
    keys(&mut w, "$\"a2X");
    assert_eq!(text(&w), "az\r\nnext");
    assert_eq!(register(&w, 'a'), ("👩‍💻界", RegisterKind::Characterwise));
    keys(&mut w, "j0X");
    assert_eq!(text(&w), "az\r\nnext");
    keys(&mut w, "$.uu");
    assert_eq!(text(&w), original);

    let original = "one\r\n\t two\r\n three\r\nfour\r\n five\r\nsix\r\n";
    let mut w = workspace(original);
    keys(&mut w, "3gJ");
    assert_eq!(text(&w), "one\t two three\r\nfour\r\n five\r\nsix\r\n");
    keys(&mut w, "j2.");
    assert_eq!(text(&w), "one\t two three\r\nfour five\r\nsix\r\n");
    keys(&mut w, "uu");
    assert_eq!(text(&w), original);
    keys(&mut w, "6gggJ");
    assert_eq!(text(&w), original, "joining must not strip the final CRLF");
}

#[test]
fn paragraph_motions_skip_empty_runs_and_respect_counts_and_graphemes() {
    let original = "one\r\n \r\nstill\r\n\r\n\r\ntwo\r\n\r\nlast 👩‍💻";
    let mut w = workspace(original);
    keys(&mut w, "4}");
    assert_eq!(w.view.cursor, 0); // A count past the edge fails as one motion.
    keys(&mut w, "}");
    assert_eq!((w.cursor_line(), w.cursor_column()), (3, 0));
    keys(&mut w, "}");
    assert_eq!(w.cursor_line(), 6);
    keys(&mut w, "{");
    assert_eq!(w.cursor_line(), 4);
    keys(&mut w, "{");
    assert_eq!(w.view.cursor, 0);
    keys(&mut w, "v3}");
    assert_eq!(w.view.selection.unwrap().anchor, 0);
    assert_eq!(&original[w.view.cursor..], "👩‍💻");
    assert_eq!(text(&w), original);
    assert_eq!(w.document.history_len(), 1);
}

#[test]
fn paragraph_operators_distinguish_linewise_and_midline_ranges() {
    let original = "  one\r\ncontinued\r\n\r\n  two\r\nmore\r\n\r\nlast 👩‍💻";
    let mut w = workspace(original);
    keys(&mut w, "^d}");
    assert_eq!(
        register(&w, '"'),
        ("  one\ncontinued\n", RegisterKind::Linewise)
    );
    assert_eq!(text(&w), "\r\n  two\r\nmore\r\n\r\nlast 👩‍💻");
    keys(&mut w, "j.");
    assert_eq!(text(&w), "\r\n\r\nlast 👩‍💻");
    keys(&mut w, "uu");
    assert_eq!(text(&w), original);

    keys(&mut w, "gg^ld}");
    assert_eq!(
        register(&w, '"'),
        ("ne\ncontinued", RegisterKind::Characterwise)
    );
    assert_eq!(text(&w), "  o\r\n\r\n  two\r\nmore\r\n\r\nlast 👩‍💻");
    keys(&mut w, "G0d}");
    assert_eq!(register(&w, '"'), ("last 👩‍💻", RegisterKind::Characterwise));
    assert!(text(&w).ends_with("more\r\n\r\n"));
}

#[test]
fn insert_word_delete_is_grapheme_safe_grouped_and_recomputed_by_dot() {
    let original = "first cafe\u{301}\t\r\nsecond 👩‍💻  \r\n";
    let mut w = workspace(original);
    keys(&mut w, "yiwA");
    w.handle(Input::Control('w'));
    keys(&mut w, "done\x1b");
    assert_eq!(text(&w), "first done\r\nsecond 👩‍💻  \r\n");
    assert_eq!(register(&w, '"').0, "first");
    keys(&mut w, "j.");
    assert_eq!(text(&w), "first done\r\nsecond done\r\n");
    keys(&mut w, "uu");
    assert_eq!(text(&w), original);

    keys(&mut w, "gg0i");
    w.handle(Input::Control('w'));
    assert_eq!(text(&w), original);
    keys(&mut w, "\x1bj0i");
    w.handle(Input::Control('w'));
    keys(&mut w, "\x1b");
    assert_eq!(text(&w), "first cafe\u{301}\tsecond 👩‍💻  \r\n");
}

#[test]
fn insert_line_keys_move_to_physical_edges_without_leaving_insert() {
    let mut w = workspace("  café  \r\nnext\r\n");
    keys(&mut w, "wi");
    w.handle(Input::Control('a'));
    assert_eq!(w.view.cursor, 0);
    keys(&mut w, "<");
    w.handle(Input::Control('e'));
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert_eq!(w.view.cursor, "<  café  ".len());
    keys(&mut w, ">\x1b");
    assert_eq!(text(&w), "<  café  >\r\nnext\r\n");
    keys(&mut w, "uu");
    assert_eq!(text(&w), "  café  \r\nnext\r\n");
}

#[test]
fn block_insert_word_delete_mirrors_without_eating_text_before_the_block() {
    let mut w = workspace("beforeA\r\nbeforeB\r\n");
    keys(&mut w, "6l\x16jIone two ");
    w.handle(Input::Control('w'));
    assert_eq!(text(&w), "beforeone A\r\nbeforeone B\r\n");
    w.handle(Input::Control('w'));
    w.handle(Input::Control('w'));
    keys(&mut w, "X\x1b");
    assert_eq!(text(&w), "beforeXA\r\nbeforeXB\r\n");
    keys(&mut w, "u");
    assert_eq!(text(&w), "beforeA\r\nbeforeB\r\n");
}

#[test]
fn visual_put_replaces_uses_named_source_and_gv_selects_replacement() {
    let mut w = workspace("cat dog owl");
    keys(&mut w, "\"ayiw w");
    keys(&mut w, "viw\"ap");
    assert_eq!(text(&w), "cat cat owl");
    assert_eq!(register(&w, '"').0, "dog");
    keys(&mut w, "gv");
    assert_eq!(
        w.document
            .slice(w.view.selection.unwrap().range(&w.document, w.view.cursor)),
        "cat"
    );
    keys(&mut w, "\u{1b}wviw\"aP");
    assert_eq!(text(&w), "cat cat cat");
    assert_eq!(register(&w, '"').0, "dog");
    keys(&mut w, "uu");
    assert_eq!(text(&w), "cat dog owl");
}

#[test]
fn linewise_visual_put_uses_destination_newline_and_repeats_with_fresh_register_text() {
    let mut w = workspace("cat\r\ndog\r\nowl\r\nend");
    keys(&mut w, "\"ayiwjV\"a2P");
    assert_eq!(text(&w), "cat\r\ncat\r\ncat\r\nowl\r\nend");
    keys(&mut w, "2j\"ayiwj.");
    assert_eq!(text(&w), "cat\r\ncat\r\ncat\r\nowl\r\nowl\r\nowl\r\n");
    keys(&mut w, "u");
    assert_eq!(text(&w), "cat\r\ncat\r\ncat\r\nowl\r\nend");
}

#[test]
fn remembered_selection_tracks_insertions_and_undo_invalidates_it() {
    let mut w = workspace("α βγ δ");
    keys(&mut w, "wvl\u{1b}0i界\u{1b}gv");
    let s = w.view.selection.unwrap();
    assert_eq!(w.document.slice(s.range(&w.document, w.view.cursor)), "βγ");
    keys(&mut w, "\u{1b}ugv");
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.message.contains("No previous"));
}

#[test]
fn visual_join_rejects_a_single_row_and_an_over_limit_selection_atomically() {
    for keys_to_join in ["VJ", "vlgJ"] {
        let mut w = workspace("one\r\ntwo");
        keys(&mut w, keys_to_join);
        assert_eq!(text(&w), "one\r\ntwo");
        assert!(w.view.selection.is_some());
        assert!(w.message.contains("two or more lines"));
    }
    let source = "row\r\n".repeat(10_001) + "last";
    for keys_to_join in ["VGJ", "VGgJ"] {
        let mut w = workspace(&source);
        keys(&mut w, keys_to_join);
        assert_eq!(text(&w), source);
        assert!(w.message.contains("Join limit"));
        assert!(!w.document.is_dirty());
    }
}

#[test]
fn visual_increment_handles_unicode_endings_and_excludes_the_following_line() {
    for suffix in ["é", "e\u{301}", "👩‍💻"] {
        for (selection, rest) in [("vl", ""), ("vl", "\n9"), ("vl", "\r\n9"), ("v$", "\r\n9")] {
            let source = format!("1{suffix}{rest}");
            let mut w = workspace(&source);
            keys(&mut w, selection);
            assert!(w.handle(Input::Control('a')).is_none());
            assert_eq!(text(&w), format!("2{suffix}{rest}"));
            assert!(w.view.selection.is_none());
            keys(&mut w, "u");
            assert_eq!(text(&w), source);
        }
    }
}

#[test]
fn number_bounds_are_explicit_and_minimum_signed_value_can_be_incremented() {
    let mut w = workspace("-170141183460469231731687303715884105727");
    w.handle(Input::Control('x'));
    assert_eq!(text(&w), i128::MIN.to_string());
    w.handle(Input::Control('a'));
    assert_eq!(text(&w), (i128::MIN + 1).to_string());

    let source = format!("a 1\nz {}\nb 2", "9".repeat(42));
    let mut w = workspace(&source);
    keys(&mut w, "VGg");
    w.handle(Input::Control('a'));
    assert_eq!(text(&w), source);
    assert_eq!(w.message, "Number out of range");
    assert!(!w.document.is_dirty());

    for (source, key) in [
        ("a 0x01\r\nb 0xffffffffffffffff".into(), 'a'),
        (format!("a 0b01\nb 0b{}", "1".repeat(64)), 'a'),
        ("a 0x01\nb 0x0".into(), 'x'),
        ("a 0b1\nb 0b0".into(), 'x'),
    ] {
        let mut w = workspace(&source);
        keys(&mut w, "VG");
        w.handle(Input::Control(key));
        assert_eq!(text(&w), source);
        assert_eq!(w.message, "Number out of range");
        assert!(!w.document.is_dirty());
    }
}

#[test]
fn macro_commands_repeat_motion_and_insert_and_do_not_replay_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.txt");
    std::fs::write(&path, "cat dog owl bat").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "qaciW!\u{1b}");
    save(&mut w);
    keys(&mut w, "wq2@a@@");
    assert_eq!(w.recording_macro(), None);
    assert_eq!(text(&w), "! ! ! !");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "! dog owl bat");
    keys(&mut w, "u");
    assert_eq!(text(&w), "! ! ! bat");
}

#[test]
fn macro_append_and_recursive_playback_are_bounded() {
    let mut w = workspace("abcdefgh");
    keys(&mut w, "qaxqqAxq@a");
    assert_eq!(text(&w), "efgh");
    keys(&mut w, "qA@aq@a");
    assert!(w.message.contains("Recursive"));
    assert_eq!(text(&w), "");
    assert_eq!(w.modal.mode(), Mode::Normal);
}

#[test]
fn macro_budget_abort_closes_insert_without_running_the_remaining_body() {
    let mut w = workspace("base");
    keys(&mut w, "qa9999lI!\x1bq@a");
    assert!(w.message.contains("limit"));
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert_eq!(text(&w), "!base");
    keys(&mut w, "u");
    assert_eq!(text(&w), "base");
}

#[test]
fn unsupported_macro_action_reports_both_the_stop_and_the_command_error() {
    let mut w = workspace("abc");
    keys(&mut w, "qaxquqag;");
    assert_eq!(w.recording_macro(), None);
    assert!(w.message.contains("Recording a stopped"));
    assert!(w.message.contains("previous a kept"));
    assert!(w.message.contains("No diagnostics"));
    keys(&mut w, "@a");
    assert_eq!(text(&w), "bc");
}

#[test]
fn macro_word_search_waits_for_the_new_snapshot_before_editing() {
    let mut w = workspace("foo a foo b foo");
    let mut worker = den::workspace::SearchWorker::default();
    keys(&mut w, "qa");
    let Some(Effect::Search(request)) = w.handle(Input::Char('*')) else {
        panic!("expected search");
    };
    w.finish_search(worker.run(request));
    keys(&mut w, "ciwX\x1bq0@");
    assert_eq!(text(&w), "foo a X b foo");
    let Some(Effect::Search(request)) = w.handle(Input::Char('a')) else {
        panic!("expected a fresh search on replay");
    };
    assert_eq!(text(&w), "foo a X b foo");
    assert!(w.finish_search(worker.run(request)).is_none());
    assert_eq!(text(&w), "foo a X b X");
}

#[test]
fn counted_macro_replays_an_accepted_regex_and_stops_before_a_suffix_on_no_match() {
    let mut w = workspace("start a1 a2 a3");
    let mut worker = den::workspace::SearchWorker::default();
    keys(&mut w, "qa/");
    w.handle(Input::Control('t'));
    w.handle(Input::Control('t'));
    let Some(Effect::Search(request)) = w.handle(Input::Paste("a[0-9]".into())) else {
        panic!("expected preview");
    };
    w.finish_search(worker.run(request));
    w.handle(Input::Enter);
    keys(&mut w, "ciwX\x1bq03@");
    let Some(Effect::Search(request)) = w.handle(Input::Char('a')) else {
        panic!("expected macro search");
    };
    let mut pending = Some(request);
    while let Some(request) = pending {
        pending = w.finish_search(worker.run(request));
    }
    assert_eq!(text(&w), "start X X X");
    assert_eq!(w.message, "Pattern not found");
    assert_eq!(w.modal.mode(), Mode::Normal);
}

#[test]
fn nested_macro_resumes_both_frames_after_search() {
    let mut w = workspace("a hit b hit c hit");
    let mut worker = den::workspace::SearchWorker::default();
    keys(&mut w, "qa/");
    let Some(Effect::Search(request)) = w.handle(Input::Paste("hit".into())) else {
        panic!("expected preview");
    };
    w.finish_search(worker.run(request));
    keys(&mut w, "\nxqqb@");
    let Some(Effect::Search(request)) = w.handle(Input::Char('a')) else {
        panic!("expected nested recording search");
    };
    w.finish_search(worker.run(request));
    keys(&mut w, "r!q@");
    let Some(Effect::Search(request)) = w.handle(Input::Char('b')) else {
        panic!("expected nested playback search");
    };
    assert!(w.finish_search(worker.run(request)).is_none());
    assert_eq!(text(&w), "a it b !t c !t");
}

#[test]
fn cancel_drops_the_search_macro_suffix_even_if_the_worker_already_finished() {
    let mut w = workspace("foo foo foo");
    let mut worker = den::workspace::SearchWorker::default();
    keys(&mut w, "qa");
    let Some(Effect::Search(request)) = w.handle(Input::Char('*')) else {
        panic!("expected search");
    };
    w.finish_search(worker.run(request));
    keys(&mut w, "xq0@");
    let Some(Effect::Search(request)) = w.handle(Input::Char('a')) else {
        panic!("expected macro search");
    };
    let late = worker.run(request);
    w.handle(Input::Escape);
    assert!(w.finish_search(late).is_none());
    assert_eq!(text(&w), "foo oo foo");
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn clipboard_change_does_not_record_an_orphaned_insert_session() {
    let mut w = workspace("one two");
    keys(&mut w, "qa\"+ci");
    assert!(matches!(
        w.handle(Input::Char('w')),
        Some(Effect::Clipboard { copy: Some(_) })
    ));
    assert_eq!(w.recording_macro(), None);
    assert!(w.message.contains("Recording a stopped"));
    w.finish_clipboard(Ok(None));
    keys(&mut w, "Z\x1blx");
    let edited = text(&w);
    keys(&mut w, "0@a");
    assert_eq!(text(&w), edited);
}

#[test]
fn macro_stops_if_a_recorded_change_cannot_enter_insert() {
    let mut w = workspace("(cat) dog");
    keys(&mut w, "qaci(X\u{1b}2wq@a");
    assert!(w.message.contains("No matching text object"));
    assert_eq!(text(&w), "(X) dog");
    assert_eq!(w.modal.mode(), Mode::Normal);
}

#[test]
fn word_objects_count_unicode_and_distinguish_word_and_big_word() {
    let mut w = workspace("déjà-vu next !");
    keys(&mut w, "yiw");
    assert_eq!(register(&w, '0').0, "déjà");
    keys(&mut w, "yiW");
    assert_eq!(register(&w, '0').0, "déjà-vu");
    keys(&mut w, "d2aW");
    assert_eq!(text(&w), "!");
    keys(&mut w, "u");
    assert_eq!(text(&w), "déjà-vu next !");
}

#[test]
fn nested_pairs_escaped_quotes_and_empty_pairs() {
    let mut w = workspace("outer(a(界), 'x\\'y') ()");
    keys(&mut w, "9ld2i(");
    assert_eq!(text(&w), "outer() ()");
    keys(&mut w, "ci(X\u{1b}");
    assert_eq!(text(&w), "outer(X) ()");
    keys(&mut w, "uu");
    assert_eq!(text(&w), "outer(a(界), 'x\\'y') ()");
    keys(&mut w, "gg14lyi'");
    assert_eq!(register(&w, '0').0, "x\\'y");
}

#[test]
fn paragraph_objects_are_linewise_and_missing_object_dot_is_non_destructive() {
    let mut w = workspace("one\r\ntwo\r\n\r\n(cat)\r\ndog");
    keys(&mut w, "vap");
    assert_eq!(w.modal.mode(), Mode::Visual(SelectionKind::Linewise));
    keys(&mut w, "dci(X\u{1b}j.");
    assert_eq!(text(&w), "(X)\r\ndog");
    assert!(w.message.contains("No matching"));
    assert_eq!(w.modal.mode(), Mode::Normal);
}

#[test]
fn block_yank_selects_whole_wide_graphemes_and_keeps_ragged_rows() {
    let mut w = workspace("abc\nx\n界yz\nlast");
    keys(&mut w, "l\u{16}2jo");
    let block = w.visual_block().unwrap();
    assert_eq!(block.columns, 1..2);
    keys(&mut w, "\u{1b}gggvy");
    assert_eq!(register(&w, '0'), ("b\n\n界", RegisterKind::Blockwise));
    assert!(!w.document.is_dirty());
    assert_eq!(w.view.cursor, 1);
}

#[test]
fn block_change_mirrors_single_line_edits_and_undoes_as_one_transaction() {
    let mut w = workspace("abcd\r\na\r\nabc\r\nzxyz\r\n1234\r\n8901");
    keys(&mut w, "l\u{16}l2jc界");
    w.handle(Input::Backspace);
    keys(&mut w, "X\n\u{1b}");
    assert_eq!(text(&w), "aXd\r\naX\r\naX\r\nzxyz\r\n1234\r\n8901");
    assert_eq!(register(&w, '1'), ("bc\n\nbc", RegisterKind::Blockwise));
    keys(&mut w, "3j.");
    assert_eq!(text(&w), "aXd\r\naX\r\naX\r\nzXz\r\n1X4\r\n8X1");
    keys(&mut w, "uu");
    assert_eq!(text(&w), "abcd\r\na\r\nabc\r\nzxyz\r\n1234\r\n8901");
}

#[test]
fn block_insert_and_append_are_repeatable_across_ragged_lines() {
    let mut w = workspace("abc\nx\nabc\nabc");
    keys(&mut w, "l\u{16}jI!\u{1b}");
    assert_eq!(text(&w), "a!bc\nx!\nabc\nabc");
    keys(&mut w, "2j.");
    assert_eq!(text(&w), "a!bc\nx!\na!bc\na!bc");
    keys(&mut w, "uuggl\u{16}jlA!\u{1b}");
    assert_eq!(text(&w), "abc!\nx  !\nabc\nabc");
    keys(&mut w, "u");
    assert_eq!(text(&w), "abc\nx\nabc\nabc");
}

#[test]
fn block_put_pads_extends_eof_counts_and_is_one_transaction() {
    let mut w = workspace("abc\ndef\nghi\nx");
    keys(&mut w, "l\u{16}2jyGp");
    assert_eq!(text(&w), "abc\ndef\nghi\nxb\n e\n h");
    keys(&mut w, "u2p");
    assert_eq!(text(&w), "abc\ndef\nghi\nxbb\n ee\n hh");
    keys(&mut w, "u");
    assert_eq!(text(&w), "abc\ndef\nghi\nx");
}

#[test]
fn block_visual_put_cycles_source_rows_and_can_keep_registers() {
    let mut w = workspace("one\ntwo\nabc\ndef\nghi");
    keys(&mut w, "\u{16}j\"ay2j0\u{16}2j\"aP");
    assert_eq!(text(&w), "one\ntwo\nobc\ntef\nohi");
    assert_eq!(register(&w, '"'), ("o\nt", RegisterKind::Blockwise));
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\ntwo\nabc\ndef\nghi");
}

#[test]
fn surround_is_atomic_and_dot_reselects_new_text() {
    let mut w = workspace("cat dog owl");
    keys(&mut w, "gs(3w.");
    assert_eq!(text(&w), "(cat) (dog) owl");
    keys(&mut w, "cs([ds[");
    assert_eq!(text(&w), "(cat) dog owl");
    keys(&mut w, "wviwS\"");
    assert_eq!(text(&w), "(cat) dog \"owl\"");
    keys(&mut w, "u");
    assert_eq!(text(&w), "(cat) dog owl");
}

#[test]
fn closing_delimiter_surround_commands_preserve_content_and_resolve_each_target() {
    let original = "(( 界 ))\r\n{\r\n  Ω\r\n}\r\n{next}\r\n";
    let mut w = workspace(original);
    keys(&mut w, "3lds)");
    assert_eq!(text(&w), "( 界 )\r\n{\r\n  Ω\r\n}\r\n{next}\r\n");
    keys(&mut w, "j0cs}]4gg."); // Dot must not change a line with no brace pair.
    assert_eq!(text(&w), "( 界 )\r\n[\r\n  Ω\r\n]\r\n{next}\r\n");
    keys(&mut w, "5gg.");
    assert_eq!(text(&w), "( 界 )\r\n[\r\n  Ω\r\n]\r\n[next]\r\n");
    keys(&mut w, "uuu");
    assert_eq!(text(&w), original);
}

#[test]
fn comment_toggle_handles_indentation_mixed_lines_and_repeat() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.py");
    std::fs::write(&path, "  one\r\n\t# two\r\n\r\nthree\r\nfour").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "2gcc");
    assert_eq!(text(&w), "  # one\r\n\t# two\r\n\r\nthree\r\nfour");
    keys(&mut w, "3j.");
    assert_eq!(text(&w), "  # one\r\n\t# two\r\n\r\n# three\r\n# four");
    keys(&mut w, "ggVjgc");
    assert_eq!(text(&w), "  one\r\n\ttwo\r\n\r\n# three\r\n# four");
    keys(&mut w, "uuu");
    assert_eq!(text(&w), "  one\r\n\t# two\r\n\r\nthree\r\nfour");
}

#[test]
fn open_comment_uses_rust_open_line_indentation_and_groups_typing_with_the_leader() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("main.rs");
    let original = "fn main() {\r\n    run();\r\n}\r\n";
    std::fs::write(&path, original).unwrap();
    let mut w = Workspace::open(&path).unwrap();

    keys(&mut w, "gco");
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert_eq!(text(&w), "fn main() {\r\n    // \r\n    run();\r\n}\r\n");
    keys(&mut w, "下面\u{1b}u");
    assert_eq!(text(&w), original);
    keys(&mut w, "jgcOabove\u{1b}");
    assert_eq!(
        text(&w),
        "fn main() {\r\n    // above\r\n    run();\r\n}\r\n"
    );
    keys(&mut w, "u");
    assert_eq!(text(&w), original);
}

#[test]
fn open_comment_repeats_at_new_indentation_and_preserves_unterminated_eof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.lua");
    let original = "one\n\ttwo";
    std::fs::write(&path, original).unwrap();
    let mut w = Workspace::open(&path).unwrap();

    keys(&mut w, "2gconote\u{1b}");
    assert_eq!(text(&w), "one\n-- note\n-- note\n\ttwo");
    keys(&mut w, "j1.");
    assert_eq!(text(&w), "one\n-- note\n-- note\n\ttwo\n\t-- note");
    keys(&mut w, "uu");
    assert_eq!(text(&w), original);
}

#[test]
fn open_comment_macros_replay_and_unknown_file_types_stay_in_normal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.py");
    std::fs::write(&path, "one\ntwo").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "qagcOnote\u{1b}qjj@a");
    assert_eq!(text(&w), "# note\none\n# note\ntwo");

    let mut scratch = workspace("one\ntwo");
    keys(&mut scratch, "gco");
    assert_eq!(scratch.modal.mode(), Mode::Normal);
    assert_eq!(text(&scratch), "one\ntwo");
    assert_eq!(scratch.message, "No comment; Esc");
    keys(&mut scratch, "ddQ\x1b");
    assert_eq!(text(&scratch), "one\ntwo");
    assert!(!scratch.should_quit);
}

#[test]
fn toggle_comment_keeps_shebangs_and_rust_doc_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    for (name, prefix, comment, code) in [
        (
            "code.rs",
            "//! module docs\n/// public docs\n",
            "// fn f() {}",
            "fn f() {}",
        ),
        ("run.sh", "#!/bin/sh\n", "# echo ready", "echo ready"),
        ("run.js", "#!/usr/bin/env node\n", "// run();", "run();"),
        ("run.lua", "#!/usr/bin/env lua\n", "-- run()", "run()"),
        (
            "run.rs",
            "#!/usr/bin/env rust-script\n",
            "// fn main() {}",
            "fn main() {}",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("{prefix}{code}\n")).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        keys(&mut w, "VGgc");
        assert_eq!(text(&w), format!("{prefix}{comment}\n"));
        keys(&mut w, "ggVGgc");
        assert_eq!(text(&w), format!("{prefix}{code}\n"));
    }
}

#[test]
fn rust_banners_and_inner_attributes_are_not_protected_comment_leaders() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.rs");
    std::fs::write(&path, "#![allow(dead_code)]\n//// banner").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "gccjgcc");
    assert_eq!(text(&w), "// #![allow(dead_code)]\n// banner");
}

#[test]
fn typing_delimiters_inserts_only_the_pressed_character() {
    for key in "()[]{}'\"`<>".chars() {
        let mut w = workspace("");
        keys(&mut w, "i");
        w.handle(Input::Char(key));
        assert_eq!(text(&w), key.to_string());
        assert_eq!(w.view.cursor, 1);
    }
    let mut w = workspace(")");
    keys(&mut w, "i(");
    assert_eq!(text(&w), "()");
    w.handle(Input::Backspace);
    assert_eq!(text(&w), ")");
    keys(&mut w, ")'");
    w.handle(Input::Paste("{{".into()));
    keys(&mut w, "\u{1b}");
    assert_eq!(text(&w), ")'{{)");
    keys(&mut w, "u");
    assert_eq!(text(&w), ")");
    keys(&mut w, ".");
    assert_eq!(text(&w), ")'{{)");
}

#[test]
fn counted_open_line_is_one_undo_item_and_save_cancels_remaining_expansion() {
    let mut w = workspace("one\r\ntwo");
    keys(&mut w, "3o界\u{1b}");
    assert_eq!(text(&w), "one\r\n界\r\n界\r\n界\r\ntwo");
    keys(&mut w, "u4iX");
    w.handle(Input::Control('s'));
    keys(&mut w, "\u{1b}");
    assert_eq!(text(&w), "Xone\r\ntwo");
}
