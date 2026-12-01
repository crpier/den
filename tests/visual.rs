use den::{
    document::Document,
    editing::{
        Command, Input, Mode, Operator,
        registers::{RegisterKind, RegisterName},
        selection::SelectionKind,
    },
    terminal_ui,
    workspace::{Effect, Workspace},
};
use ratatui::{Terminal, backend::TestBackend, style::Color};

fn workspace(text: &str) -> Workspace {
    Workspace::new(Document::from_text(text))
}
fn keys(w: &mut Workspace, keys: &str) {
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
fn selected(w: &Workspace) -> String {
    let range = w.view.selection.unwrap().range(&w.document, w.view.cursor);
    w.document.slice(range)
}
fn register(w: &Workspace, name: char) -> (&str, RegisterKind) {
    let value = w.registers.get(RegisterName::parse(name)).unwrap();
    (value.text(), value.kind())
}

#[test]
fn characterwise_selection_is_inclusive_grapheme_safe_and_reversible() {
    let mut w = workspace("e\u{301}👩‍💻界abc");
    keys(&mut w, "v2l");
    assert_eq!(w.modal.mode(), Mode::Visual(SelectionKind::Characterwise));
    assert_eq!(selected(&w), "e\u{301}👩‍💻界");
    keys(&mut w, "oh");
    assert_eq!(selected(&w), "e\u{301}👩‍💻界");
    keys(&mut w, "ol");
    assert_eq!(selected(&w), "e\u{301}👩‍💻界a");
    keys(&mut w, "d");
    assert_eq!(text(&w), "bc");
    assert!(w.view.selection.is_none());
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert_eq!(
        register(&w, '"'),
        ("e\u{301}👩‍💻界a", RegisterKind::Characterwise)
    );
    keys(&mut w, "u");
    assert_eq!(text(&w), "e\u{301}👩‍💻界abc");
}

#[test]
fn canceled_block_insert_or_append_does_not_pad_short_rows_or_replace_dot() {
    for command in ['I', 'A'] {
        let mut w = workspace("abcdef\na");
        keys(&mut w, "rX3l");
        let revision = w.document.revision();
        w.handle(Input::Control('v'));
        keys(&mut w, &format!("j{command}\x1b"));
        assert_eq!(text(&w), "Xbcdef\na");
        assert_eq!(w.document.revision(), revision);
        keys(&mut w, "0l.");
        assert_eq!(text(&w), "XXcdef\na");
        keys(&mut w, "uu");
        assert_eq!(text(&w), "abcdef\na");
        assert!(!w.document.is_dirty());
    }
}

#[test]
fn rejected_block_paste_does_not_remove_accepted_typing_from_repeat() {
    let mut w = workspace("abcd\nxyzw\n123456\nuvwxyz");
    keys(&mut w, "l");
    w.handle(Input::Control('v'));
    keys(&mut w, "jlc@");
    w.handle(Input::Paste("z\ny".into()));
    keys(&mut w, "#\x1b3G0.");
    assert_eq!(text(&w), "a@#d\nx@#w\n@#3456\n@#wxyz");
    keys(&mut w, "u");
    assert_eq!(text(&w), "a@#d\nx@#w\n123456\nuvwxyz");
}

#[test]
fn mirrored_dot_keeps_input_boundaries_when_a_joiner_moves_the_caret() {
    let mut w = workspace("👩💻!\n👩💻!\n👩💻!\n👩💻!");
    keys(&mut w, "l");
    w.handle(Input::Control('v'));
    keys(&mut w, "jI\u{200d}#\x1b3G0l.");
    assert_eq!(text(&w), "👩‍💻#!\n👩‍💻#!\n👩‍💻#!\n👩‍💻#!");
}

#[test]
fn gv_after_change_selects_the_replacement_not_untouched_neighbors() {
    let mut w = workspace("abcdef");
    keys(&mut w, "lv2lcXY\x1bgv");
    assert_eq!(selected(&w), "XY");
    keys(&mut w, "d");
    assert_eq!(text(&w), "aef");

    let mut w = workspace("abcd\nefgh");
    keys(&mut w, "l");
    w.handle(Input::Control('v'));
    keys(&mut w, "ljcXY\x1bgvd");
    assert_eq!(text(&w), "ad\neh");
}

#[test]
fn gv_restores_a_newline_replacement_without_including_the_preceding_grapheme() {
    for (input, newline) in [("abc\ntail", "\n"), ("abc\r\ntail", "\r\n")] {
        for prefix in ["", "X"] {
            let mut w = workspace(input);
            keys(&mut w, "lvc");
            keys(&mut w, prefix);
            w.handle(Input::Enter);
            keys(&mut w, "\x1bgv");
            assert_eq!(selected(&w), format!("{prefix}{newline}"));
            keys(&mut w, "d");
            assert_eq!(text(&w), format!("ac{newline}tail"));
        }
    }
}

#[test]
fn gv_after_line_change_and_join_does_not_select_the_untouched_suffix() {
    let mut w = workspace("abc\nKEEP");
    keys(&mut w, "VcX");
    w.handle(Input::Delete);
    assert_eq!(text(&w), "XKEEP");
    keys(&mut w, "\x1bgv");
    assert_eq!(selected(&w), "X");
    keys(&mut w, "d");
    assert_eq!(text(&w), "KEEP");
}

#[test]
fn gv_declines_to_select_a_replacement_merged_with_untouched_graphemes() {
    for block in [false, true] {
        let mut w = workspace("👩x💻\n👩x💻");
        keys(&mut w, "l");
        if block {
            w.handle(Input::Control('v'));
            keys(&mut w, "j");
        } else {
            keys(&mut w, "v");
        }
        keys(&mut w, "c\u{200d}\x1bgv");
        assert!(w.view.selection.is_none());
        assert_eq!(w.message, "No previous visual selection");
    }
}

#[test]
fn block_end_of_line_follows_each_rows_end_for_append_delete_and_repeat() {
    let mut w = workspace("abcd\n1234567\nwxyz\nfoo\nabcdef\nqqq");
    keys(&mut w, "l");
    w.handle(Input::Control('v'));
    keys(&mut w, "2j$A!\x1b");
    assert_eq!(text(&w), "abcd!\n1234567!\nwxyz!\nfoo\nabcdef\nqqq");
    keys(&mut w, "4G0l.");
    assert_eq!(text(&w), "abcd!\n1234567!\nwxyz!\nfoo!\nabcdef!\nqqq!");
    keys(&mut w, "uu0l");
    w.handle(Input::Control('v'));
    keys(&mut w, "2j$d");
    assert_eq!(text(&w), "a\n1\nw\nfoo\nabcdef\nqqq");
    keys(&mut w, "4G0l.");
    assert_eq!(text(&w), "a\n1\nw\nf\na\nq");
}

#[test]
fn block_virtual_column_survives_mode_round_trip_and_unrelated_edit() {
    let mut w = workspace("abcd\nx\nabcd\nz");
    keys(&mut w, "3l");
    w.handle(Input::Control('v'));
    keys(&mut w, "jv");
    w.handle(Input::Control('v'));
    keys(&mut w, "j\x1b4G0xgvd");
    assert_eq!(text(&w), "abc\nx\nabc\n");
}

#[test]
fn gv_keeps_a_virtual_block_after_an_unrelated_edit_above_it() {
    let mut w = workspace("zz\nabcd\nx\nabcd");
    keys(&mut w, "2G03l");
    w.handle(Input::Control('v'));
    keys(&mut w, "jv");
    w.handle(Input::Control('v'));
    keys(&mut w, "j\x1bgg0xgv");
    assert_eq!(w.visual_block().unwrap().columns, 3..4);
    keys(&mut w, "d");
    assert_eq!(text(&w), "z\nabc\nx\nabc");
}

#[test]
fn counted_block_horizontal_motion_matches_individual_steps_across_tabs_and_wide_glyphs() {
    for text in ["abcde", "a\t👩‍💻界b"] {
        for (single, counted) in [
            ("llllll", "6l"),
            ("llllllhhhh", "6l4h"),
            ("llllllhhhhhhhh", "6l8h"),
        ] {
            let mut a = workspace(text);
            let mut b = workspace(text);
            a.handle(Input::Control('v'));
            b.handle(Input::Control('v'));
            keys(&mut a, single);
            keys(&mut b, counted);
            assert_eq!(
                a.visual_block().unwrap().columns,
                b.visual_block().unwrap().columns
            );
            assert_eq!(a.view.cursor, b.view.cursor);
        }
    }
}

#[test]
fn visual_toggling_and_escape_do_not_mutate_text_or_history() {
    let mut w = workspace("one\ntwo");
    keys(&mut w, "vlV");
    assert_eq!(selected(&w), "one\n");
    assert_eq!(w.view.selection.unwrap().anchor, 0);
    keys(&mut w, "jv");
    assert_eq!(selected(&w), "one\ntw");
    keys(&mut w, "v");
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.view.selection.is_none());
    keys(&mut w, "Vj\u{1b}");
    assert!(w.view.selection.is_none());
    assert!(!w.document.is_dirty());
    assert_eq!(w.document.undo(), None);
}

#[test]
fn linewise_selection_counts_and_delete_are_one_transaction() {
    let mut w = workspace("one\r\ntwo\r\nthree\r\nfour");
    keys(&mut w, "V2jd");
    assert_eq!(text(&w), "four");
    assert_eq!(
        register(&w, '1'),
        ("one\ntwo\nthree\n", RegisterKind::Linewise)
    );
    keys(&mut w, "u");
    assert_eq!(text(&w), "one\r\ntwo\r\nthree\r\nfour");
    w.handle(Input::Control('r'));
    assert_eq!(text(&w), "four");
}

#[test]
fn visual_yank_uses_named_register_and_returns_to_selection_start() {
    let mut w = workspace("one two\nthree");
    keys(&mut w, "wv2l\"ay");
    assert_eq!(register(&w, 'a'), ("two", RegisterKind::Characterwise));
    assert_eq!(w.view.cursor, 4);
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.view.selection.is_none());
    assert!(!w.document.is_dirty());
    keys(&mut w, "Vj\"by");
    assert_eq!(
        register(&w, 'b'),
        ("one two\nthree\n", RegisterKind::Linewise)
    );
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn backward_visual_change_replacement_and_repeat_undo_independently() {
    let mut w = workspace("abc def ghi");
    keys(&mut w, "2lv2hcX\u{1b}");
    assert_eq!(text(&w), "X def ghi");
    keys(&mut w, "w.");
    assert_eq!(text(&w), "X X ghi");
    keys(&mut w, "u");
    assert_eq!(text(&w), "X def ghi");
    keys(&mut w, "u");
    assert_eq!(text(&w), "abc def ghi");
}

#[test]
fn visual_line_change_keeps_one_crlf_and_repeats_line_extent() {
    let mut w = workspace("one\r\ntwo\r\nthree\r\nfour");
    keys(&mut w, "Vjcnew\u{1b}");
    assert_eq!(text(&w), "new\r\nthree\r\nfour");
    assert_eq!(register(&w, '1'), ("one\ntwo\n", RegisterKind::Linewise));
    keys(&mut w, "j.");
    assert_eq!(text(&w), "new\r\nnew");
    keys(&mut w, "u");
    assert_eq!(text(&w), "new\r\nthree\r\nfour");
}

#[test]
fn single_line_visual_repeat_counts_graphemes_not_bytes_or_old_coordinates() {
    let mut w = workspace("e\u{301}👩‍💻 abcdef");
    keys(&mut w, "vldw.");
    assert_eq!(text(&w), " cdef");
    keys(&mut w, "u");
    assert_eq!(text(&w), " abcdef");
}

#[test]
fn multiline_visual_repeat_keeps_final_grapheme_column_and_clips_at_eof() {
    let mut w = workspace("abc\ndef\nghi\njkl\nmno");
    keys(&mut w, "lvjd");
    assert_eq!(text(&w), "af\nghi\njkl\nmno");
    keys(&mut w, "j0.");
    assert_eq!(text(&w), "af\nl\nmno");
    keys(&mut w, "G$.");
    assert_eq!(text(&w), "af\nl\nmn");
    keys(&mut w, "u");
    assert_eq!(text(&w), "af\nl\nmno");
}

#[test]
fn percent_after_visual_end_of_line_uses_the_last_grapheme() {
    let block = "if next == document.len() || class(next) != kind {\r\n    nested([界]);\r\n}\r\n";
    for (start, kind, expected) in [
        ('V', SelectionKind::Linewise, block),
        (
            'v',
            SelectionKind::Characterwise,
            block.trim_end_matches("\r\n"),
        ),
    ] {
        let mut w = workspace(&format!("{block}tail"));
        keys(&mut w, &format!("{start}$%"));
        assert!(w.message.is_empty());
        assert_eq!(w.modal.mode(), Mode::Visual(kind));
        assert_eq!((w.cursor_line(), w.cursor_column()), (2, 0));
        assert_eq!(selected(&w), expected);
        keys(&mut w, "%");
        assert_eq!(w.view.cursor, block.find('{').unwrap());
    }
}

#[test]
fn failed_percent_keeps_the_visual_end_of_line_selection() {
    let mut w = workspace("{  \r\n}\r\n");
    keys(&mut w, "v$%");
    assert_eq!(w.message, "No matching bracket");
    assert_eq!(w.view.cursor, 3);
    assert!(w.view.selection.unwrap().to_eol);
    assert_eq!(selected(&w), "{  \r\n");
}

#[test]
fn visual_end_of_line_includes_crlf_and_repeat_reaches_new_line_end() {
    let mut w = workspace("abc\r\ndefgh\r\nlast");
    keys(&mut w, "lv$d");
    assert_eq!(text(&w), "adefgh\r\nlast");
    assert_eq!(register(&w, '"'), ("bc\n", RegisterKind::Characterwise));
    keys(&mut w, "l.");
    assert_eq!(text(&w), "adlast");
    keys(&mut w, "u");
    assert_eq!(text(&w), "adefgh\r\nlast");
}

#[test]
fn visual_yank_and_cancellation_do_not_replace_dot_recipe() {
    let mut w = workspace("abc def");
    keys(&mut w, "xve y");
    // Space is unsupported but leaves selection intact; y still yanks it.
    assert_eq!(text(&w), "bc def");
    keys(&mut w, "w.");
    assert_eq!(text(&w), "bc ef");
}

#[test]
fn black_hole_visual_delete_and_repeat_do_not_change_registers() {
    let mut w = workspace("abc def ghi");
    keys(&mut w, "ywve\"_dw.");
    assert_eq!(text(&w), "  ghi");
    assert_eq!(register(&w, '0').0, "abc ");
    assert_eq!(register(&w, '"').0, "abc ");
}

#[test]
fn empty_documents_blank_lines_and_editable_eof_are_safe() {
    for (initial, command, expected) in [
        ("", "vy", ""),
        ("", "Vd", ""),
        ("\r\nx", "vd", "x"),
        ("a\n", "GVd", "a"),
        ("a\n", "GvcX\u{1b}", "a\nX"),
    ] {
        let mut w = workspace(initial);
        keys(&mut w, command);
        assert_eq!(text(&w), expected, "{initial:?}: {command}");
        assert!(w.view.selection.is_none());
    }
}

#[test]
fn save_preserves_selection_but_external_reload_cancels_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "one two").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "v3l");
    let selection = w.view.selection;
    let Some(Effect::Save {
        request,
        quit_after,
    }) = w.handle(Input::Control('s'))
    else {
        panic!("missing save");
    };
    w.finish_save(request.write(), quit_after);
    assert_eq!(w.view.selection, selection);
    assert_eq!(selected(&w), "one ");
    std::fs::write(&path, "x").unwrap();
    let observation = w.prepare_file_check().unwrap().read();
    w.finish_file_check(observation);
    assert_eq!(text(&w), "x");
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.view.selection.is_none());
}

#[test]
fn empty_visual_put_is_non_destructive_and_visual_counts_scale_repeat_extent() {
    let mut w = workspace("abc defghi");
    keys(&mut w, "3vp");
    assert!(w.message.contains("Register is empty"));
    assert_eq!(selected(&w), "abc");
    assert_eq!(text(&w), "abc defghi");
    keys(&mut w, "d2.");
    assert_eq!(text(&w), "i");
    keys(&mut w, "u2v");
    assert_eq!(selected(&w), " d");
}

#[test]
fn core_visual_commands_do_not_require_frontend_mode_changes() {
    let mut w = workspace("abc");
    w.execute(Command::ToggleVisual(SelectionKind::Characterwise));
    w.execute(Command::ApplySelection {
        operator: Operator::Change,
        register: None,
    });
    w.execute(Command::Insert("X".into()));
    w.execute(Command::LeaveInsert);
    assert_eq!(text(&w), "Xbc");
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.view.selection.is_none());
}

#[test]
fn renderer_highlights_whole_graphemes_tabs_and_newline_placeholder_not_gutter() {
    let mut w = workspace("a\t界👩‍💻\r\nnext");
    keys(&mut w, "lv$");
    let mut terminal = Terminal::new(TestBackend::new(30, 6)).unwrap();
    let completed = terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    // TestBackend receives only leading cells of wide glyphs; inspect the full
    // rendered frame when asserting styles on their continuation cells.
    let buffer = completed.buffer;
    let background = Color::Rgb(0x24, 0x27, 0x3a);
    assert_eq!(buffer[(2, 0)].bg, background); // a
    for x in 3..=8 {
        assert_eq!(
            buffer[(x, 0)].bg,
            Color::Rgb(0x49, 0x4d, 0x64),
            "column {x}"
        );
    }
    assert_eq!(buffer[(0, 0)].bg, background); // gutter
    assert_eq!(buffer[(2, 1)].bg, background); // next line
    assert!(
        buffer
            .content()
            .iter()
            .any(|cell| cell.symbol().contains('V'))
    );
}

#[test]
fn wrapped_block_does_not_highlight_the_unused_cell_before_a_wide_glyph() {
    let mut w = workspace("12345界xyzQ");
    w.execute(Command::SoftWrap(Some(true)));
    keys(&mut w, "5l");
    w.handle(Input::Control('v'));
    let mut terminal = Terminal::new(TestBackend::new(8, 6)).unwrap();
    let frame = terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert_ne!(frame.buffer[(7, 0)].bg, Color::Rgb(0x49, 0x4d, 0x64));
    assert_eq!(frame.buffer[(2, 1)].symbol(), "界");
    assert_eq!(frame.buffer[(2, 1)].bg, Color::Rgb(0x49, 0x4d, 0x64));
    let label: String = (0..8).map(|x| frame.buffer[(x, 5)].symbol()).collect();
    assert!(label.contains("VB") && label.ends_with("1:6"), "{label}");
}

#[test]
fn narrow_command_prompt_shows_its_active_visual_mode() {
    let mut w = workspace("");
    keys(&mut w, ":abcd\x1bv");
    let mut terminal = Terminal::new(TestBackend::new(8, 6)).unwrap();
    let frame = terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let label: String = (0..8).map(|x| frame.buffer[(x, 5)].symbol()).collect();
    assert!(label.contains("VC") && label.ends_with("1:1"), "{label}");
}

#[test]
fn wrapped_active_block_marks_an_offscreen_virtual_column_on_a_short_row() {
    let mut w = workspace("01234567890123456789012345\nxy");
    w.execute(Command::SoftWrap(Some(true)));
    keys(&mut w, "20l");
    w.handle(Input::Control('v'));
    keys(&mut w, "j");
    let mut terminal = Terminal::new(TestBackend::new(18, 6)).unwrap();
    let frame = terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let row = (0..5)
        .find(|&y| frame.buffer[(2, y)].symbol() == "x")
        .unwrap();
    assert_eq!(frame.buffer[(17, row)].bg, Color::Rgb(0x49, 0x4d, 0x64));
    keys(&mut w, "I#\x1b");
    assert_eq!(w.document.line(1), format!("xy{}#", " ".repeat(18)));
}

#[test]
fn linewise_highlight_stops_at_the_last_character_and_marks_empty_lines() {
    for (width, height) in [(1, 1), (2, 2), (4, 5), (20, 6)] {
        let mut w = workspace("a\t界👩‍💻\r\n\r\nlast  \r\ntail");
        keys(&mut w, "V2j");
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let completed = terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        if width == 20 {
            let selection = Color::Rgb(0x49, 0x4d, 0x64);
            let normal = Color::Rgb(0x24, 0x27, 0x3a);
            for (row, cells) in [(0, 6), (1, 1), (2, 6), (3, 0)] {
                for x in 0..20 {
                    let expected = if (2..2 + cells).contains(&x) {
                        selection
                    } else {
                        normal
                    };
                    assert_eq!(
                        completed.buffer[(x, row)].bg,
                        expected,
                        "column {x}, row {row}"
                    );
                }
            }
            assert_eq!(selected(&w), "a\t界👩‍💻\r\n\r\nlast  \r\n");
        }
        keys(&mut w, "\u{1b}gg$v0");
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
    }
}
