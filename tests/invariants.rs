use den::{
    document::{Document, Transaction},
    editing::Input,
    workspace::Workspace,
};

#[test]
fn deterministic_edit_sequences_preserve_cursor_and_utf8_invariants() {
    let inputs = [
        Input::Char('i'),
        Input::Char('a'),
        Input::Char('A'),
        Input::Char('I'),
        Input::Char('o'),
        Input::Char('O'),
        Input::Char('h'),
        Input::Char('j'),
        Input::Char('k'),
        Input::Char('l'),
        Input::Char('0'),
        Input::Char('$'),
        Input::Char('x'),
        Input::Char('d'),
        Input::Char('c'),
        Input::Char('w'),
        Input::Char('b'),
        Input::Char('e'),
        Input::Char('2'),
        Input::Char('3'),
        Input::Char('.'),
        Input::Char('y'),
        Input::Char('p'),
        Input::Char('P'),
        Input::Char('v'),
        Input::Char('V'),
        Input::Control('v'),
        Input::Char('q'),
        Input::Char('@'),
        Input::Char('f'),
        Input::Char('r'),
        Input::Char('J'),
        Input::Char('s'),
        Input::Char('('),
        Input::Char(')'),
        Input::Char('\''),
        Input::Char('>'),
        Input::Tab,
        Input::Char('"'),
        Input::Char('_'),
        Input::Char('u'),
        Input::Control('r'),
        Input::Char('界'),
        Input::Char('\u{301}'),
        Input::Char('\u{200d}'),
        Input::Char('👩'),
        Input::Char('💻'),
        Input::Enter,
        Input::Escape,
        Input::Backspace,
        Input::Delete,
        Input::Left,
        Input::Right,
        Input::Up,
        Input::Down,
        Input::Paste("e\u{301}\r\n👩‍💻".into()),
    ];
    for initial in ["", "abc\n", "abc\r\ndef\r\n", "👩‍💻\ne\u{301}界"] {
        let mut w = Workspace::new(Document::from_text(initial));
        let mut seed = 123456789_u64;
        for step in 0..2000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let input = inputs[(seed >> 32) as usize % inputs.len()].clone();
            w.handle(input.clone());
            let snapshot = w.document.snapshot();
            assert!(w.view.cursor <= snapshot.byte_len(), "{step}: {input:?}");
            assert!(
                snapshot.is_grapheme_boundary(w.view.cursor),
                "{step}: {input:?}"
            );
            assert!(w.view.cursor <= w.document.line_end(w.cursor_line()));
            if let Some(selection) = w.view.selection {
                assert!(selection.anchor <= snapshot.byte_len());
                assert!(snapshot.is_grapheme_boundary(selection.anchor));
                let range = selection.range(&w.document, w.view.cursor);
                assert!(range.end <= snapshot.byte_len());
                assert!(snapshot.is_grapheme_boundary(range.start));
                assert!(snapshot.is_grapheme_boundary(range.end));
                assert!(matches!(w.modal.mode(), den::editing::Mode::Visual(_)));
                if let Some(block) = w.visual_block() {
                    for line in block.lines.clone() {
                        let (row, _) = block.row(&w.document, line);
                        assert!(row.start >= w.document.line_start(line));
                        assert!(row.end <= w.document.line_end(line));
                        assert!(snapshot.is_grapheme_boundary(row.start));
                        assert!(snapshot.is_grapheme_boundary(row.end));
                    }
                }
            } else {
                assert!(!matches!(w.modal.mode(), den::editing::Mode::Visual(_)));
            }
        }
    }
}

#[test]
fn undo_closes_an_open_group_without_replacing_its_recorded_redo_cursor() {
    let mut d = Document::from_text("");
    d.begin_group();
    d.apply(Transaction::replace(0..0, "abc"), 0, 3).unwrap();
    assert_eq!(d.undo(), Some(0));
    assert_eq!(d.redo(), Some(3));
}

#[test]
fn backward_graphemes_match_unicode_segmentation_with_prefixes_and_rope_chunks() {
    use unicode_segmentation::UnicodeSegmentation;
    let text = format!("{}e\u{301}lan.foo 👩‍💻 👨‍👩‍👧‍👦 🇫🇷\r\nnext", "a".repeat(4100));
    let document = Document::from_text(&text);
    let mut at = text.len();
    for (start, _) in text.grapheme_indices(true).rev() {
        assert_eq!(document.previous_grapheme(at), start);
        at = start;
    }
    assert_eq!(document.previous_grapheme(0), 0);
}

#[test]
fn invalid_cursor_is_rejected_without_mutation() {
    let mut d = Document::from_text("é");
    assert!(d.apply(Transaction::replace(0..0, "x"), 1, 0).is_err());
    assert!(d.apply(Transaction::replace(0..0, "x"), 0, 2).is_err());
    assert_eq!(d.snapshot().to_string(), "é");
}
