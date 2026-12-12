use crate::{
    document::{Document, Edit, ImageReference, RichPart, RichSpan, RichText, Transaction},
    editing::{
        Input, Mode,
        registers::{RegisterKind, RegisterName, RegisterValue},
        selection::SelectionKind,
    },
    workspace::Workspace,
};
use std::sync::Arc;

fn image(label: &str, pixel: u8) -> ImageReference {
    ImageReference {
        label: label.into(),
        bytes: Arc::from([pixel, 2, 3]),
        mime_type: "image/png".into(),
        filename: Some("fixture.png".into()),
        pixel_size: Some((1, 1)),
    }
}

fn mixed() -> RichText {
    let quote = "```rust\nlet π = 3;\n```";
    let image = image("[screenshot]", 1);
    let start = "intro\n".len();
    let end = start + quote.len();
    RichText::new(
        format!("intro\n{quote}\n{}\nend", image.label),
        vec![
            RichSpan {
                range: start..end,
                part: RichPart::Annotation {
                    label: "src/main.rs:4".into(),
                },
            },
            RichSpan {
                range: end + 1..end + 1 + image.label.len(),
                part: RichPart::Image(image),
            },
        ],
    )
    .unwrap()
}

fn draft(content: &RichText) -> Document {
    let mut document = Document::from_pi_draft("");
    document.replace_rich(0..0, content.clone(), 0, 0).unwrap();
    document
}

fn keys(w: &mut Workspace, sequence: &str) {
    for key in sequence.chars() {
        w.handle(match key {
            '\x16' => Input::Control('v'),
            '\x12' => Input::Control('r'),
            '\x1b' => Input::Escape,
            c => Input::Char(c),
        });
    }
}

fn name(c: char) -> Option<RegisterName> {
    RegisterName::parse(c)
}

#[test]
fn mixed_visual_yank_delete_and_put_round_trip_between_drafts() {
    let content = mixed();
    let mut source = Workspace::new(draft(&content));
    keys(&mut source, "ggVG\"ay");
    let saved = source.registers.get(name('a')).unwrap().clone();
    assert_eq!(saved.kind(), RegisterKind::Linewise);
    assert_eq!(saved.text(), format!("{}\n", content.text()));
    assert_eq!(saved.content().spans(), content.spans());

    keys(&mut source, "ggVGd");
    assert!(source.document.is_empty());
    assert_eq!(source.registers.get(name('1')), Some(&saved));
    keys(&mut source, "u");
    assert_eq!(source.document.rich_content(), content);
    keys(&mut source, "\x12");
    assert!(source.document.rich_spans().is_empty());
    drop(source);

    let mut other = Workspace::new(Document::from_pi_draft(""));
    other.registers.write(name('a'), saved.clone(), true);
    keys(&mut other, "\"aP");
    assert_eq!(&other.document.rich_content(), saved.content());
    let RichPart::Image(source_image) = &content.spans()[1].part else {
        panic!("expected image")
    };
    let RichPart::Image(put_image) = &other.document.rich_spans()[1].part else {
        panic!("expected image")
    };
    assert!(Arc::ptr_eq(&source_image.bytes, &put_image.bytes));
    keys(&mut other, "u\x12");
    assert_eq!(&other.document.rich_content(), saved.content());
}

#[test]
fn rich_put_into_plain_buffer_keeps_register_cursor_and_visual_selection() {
    let value = RegisterValue::from_content(mixed(), RegisterKind::Characterwise);
    for (keys_to_select, kind) in [
        ("", Mode::Normal),
        ("vl", Mode::Visual(SelectionKind::Characterwise)),
        ("Vj", Mode::Visual(SelectionKind::Linewise)),
        ("\x16j", Mode::Visual(SelectionKind::Blockwise)),
    ] {
        let mut editor = Workspace::new(Document::from_text("alpha\nbeta"));
        editor.registers.write(name('a'), value.clone(), true);
        keys(&mut editor, keys_to_select);
        assert_eq!(editor.modal.mode(), kind);
        let cursor = editor.view.cursor;
        let selection = editor.view.selection;
        let revision = editor.document.revision();
        keys(&mut editor, "\"ap");
        assert_eq!(editor.document.revision(), revision);
        assert_eq!(editor.modal.mode(), kind);
        assert_eq!(editor.view.cursor, cursor);
        assert_eq!(editor.view.selection, selection);
        assert_eq!(editor.registers.get(name('a')), Some(&value));
        assert_eq!(editor.registers.get(None), Some(&value));
        assert!(editor.message.contains("plain text only"));
    }
}

#[test]
fn visual_put_exchanges_full_image_even_when_projection_is_identical() {
    let old = RichText::image(image("[image]", 1)).unwrap();
    let new = RichText::image(image("[image]", 9)).unwrap();
    let mut w = Workspace::new(draft(&old));
    w.registers.write(
        name('a'),
        RegisterValue::from_content(new.clone(), RegisterKind::Characterwise),
        true,
    );
    keys(&mut w, "lv\"ap");
    assert_eq!(w.document.rich_content(), new);
    assert_eq!(w.registers.get(None).unwrap().content(), &old);
    keys(&mut w, "u");
    assert_eq!(w.document.rich_content(), old);
    keys(&mut w, "\x12");
    assert_eq!(w.document.rich_content(), new);
}

#[test]
fn block_yank_keeps_full_images_and_refuses_partial_image_deletion() {
    let image = image("[x]", 1);
    let content = RichText::new(
        "[x]\tA\n[x]\tB",
        vec![
            RichSpan {
                range: 0..3,
                part: RichPart::Image(image.clone()),
            },
            RichSpan {
                range: 6..9,
                part: RichPart::Image(image),
            },
        ],
    )
    .unwrap();
    let mut w = Workspace::new(draft(&content));
    keys(&mut w, "\x16jd");
    assert_eq!(w.document.rich_content(), content);
    assert_eq!(w.modal.mode(), Mode::Visual(SelectionKind::Blockwise));
    assert!(w.registers.get(None).is_none());
    keys(&mut w, "\x1bgg\x16j$y");
    let captured = w.registers.get(None).unwrap().clone();
    assert_eq!(captured.kind(), RegisterKind::Blockwise);
    assert_eq!(captured.text(), "[x] A\n[x] B");
    assert_eq!(captured.content().spans(), content.spans());

    let mut destination = Workspace::new(Document::from_pi_draft("x"));
    destination.registers.write(None, captured, true);
    keys(&mut destination, "P");
    assert_eq!(destination.document.rich_content().text(), "[x] Ax\n[x] B");
    assert_eq!(destination.document.rich_spans()[1].range, 7..10);
    keys(&mut destination, "u\x12");
    assert_eq!(destination.document.rich_spans().len(), 2);
}

#[test]
fn characterwise_delete_and_adjacent_put_treat_image_label_as_an_atom() {
    let content = RichText::image(image("[image]", 1)).unwrap();
    let mut w = Workspace::new(draft(&content));
    keys(&mut w, "lx");
    assert!(w.document.is_empty());
    assert_eq!(w.registers.get(name('-')).unwrap().content(), &content);
    keys(&mut w, "u");
    assert_eq!(w.document.rich_content(), content);
    w.registers.write(
        None,
        RegisterValue::new("suffix", RegisterKind::Characterwise),
        true,
    );
    keys(&mut w, "p");
    assert_eq!(w.document.rich_content().text(), "[image]suffix");
    assert_eq!(w.document.rich_spans(), content.spans());
}

#[test]
fn annotation_projection_edits_and_rejected_transactions_preserve_metadata() {
    let content = mixed();
    let mut d = draft(&content);
    let quote = content.spans()[0].range.clone();
    let at = content.text().find('π').unwrap();
    d.begin_group();
    d.apply(Transaction::replace(at..at + 'π'.len_utf8(), "var"), 0, 0)
        .unwrap();
    d.apply(Transaction::replace(quote.start..quote.start, "\n"), 0, 0)
        .unwrap();
    d.end_group(0);
    assert_eq!(d.rich_spans()[0].range, quote.start + 1..quote.end + 2);
    assert_eq!(
        d.rich_spans()[1].range.start,
        content.spans()[1].range.start + 2
    );
    let excerpt = d.rich_slice(at + 1..at + 4).unwrap();
    assert_eq!(excerpt.text(), "var");
    assert!(!excerpt.is_rich());
    let before = d.rich_content();
    let revision = d.revision();
    let bad = Transaction {
        edits: vec![
            Edit {
                range: 0..1,
                text: "X".into(),
            },
            Edit {
                range: quote.start..quote.start + 4,
                text: String::new(),
            },
        ],
    };
    assert!(d.apply(bad, 0, 0).is_err());
    assert_eq!(d.rich_content(), before);
    assert_eq!(d.revision(), revision);
    assert!(d.undo().is_some());
    assert_eq!(d.rich_content(), content);
    assert!(d.redo().is_some());
    assert_eq!(d.rich_content(), before);
}

#[test]
fn uppercase_append_and_crlf_put_remap_spans_and_keep_register_shape() {
    let content = RichText::new(
        "first\r\n[figure]",
        vec![RichSpan {
            range: 7..15,
            part: RichPart::Image(image("[figure]", 1)),
        }],
    )
    .unwrap();
    let normalized = RegisterValue::from_content(content, RegisterKind::Blockwise);
    assert_eq!(normalized.content().spans()[0].range, 6..14);
    let mut w = Workspace::new(Document::from_pi_draft("x\r\ny"));
    w.registers.write(name('a'), normalized, true);
    let next = RichText::image(image("[other]", 7)).unwrap();
    w.registers.write(
        name('A'),
        RegisterValue::from_content(next, RegisterKind::Linewise),
        true,
    );
    let appended = w.registers.get(name('a')).unwrap();
    assert_eq!(appended.kind(), RegisterKind::Linewise);
    assert_eq!(appended.text(), "first\n[figure][other]\n");
    assert_eq!(appended.content().spans()[1].range, 14..21);
    keys(&mut w, "\"aP");
    assert_eq!(
        w.document.rich_content().text(),
        "first\r\n[figure][other]\r\nx\r\ny"
    );
    assert_eq!(w.document.rich_spans()[0].range, 7..15);
    assert_eq!(w.document.rich_spans()[1].range, 15..22);
}

#[test]
fn plain_prose_yanked_from_rich_draft_is_compatible_with_plain_document() {
    let mut source = Workspace::new(draft(&mixed()));
    keys(&mut source, "ggyiw");
    let value = source.registers.get(None).unwrap().clone();
    assert_eq!(value.text(), "intro");
    assert!(!value.content().is_rich());

    let mut destination = Workspace::new(Document::from_text("end"));
    destination.registers.write(None, value, true);
    keys(&mut destination, "P");
    assert_eq!(destination.document.rich_content().text(), "introend");
}

#[test]
fn counted_rich_put_duplicates_labels_without_copying_pixels() {
    let value = RichText::image(image("[image]", 1)).unwrap();
    let mut w = Workspace::new(Document::from_pi_draft(""));
    w.registers.write(
        None,
        RegisterValue::from_content(value.clone(), RegisterKind::Characterwise),
        true,
    );
    keys(&mut w, "3P");
    assert_eq!(w.document.rich_content().text(), "[image][image][image]");
    let RichPart::Image(original) = &value.spans()[0].part else {
        panic!("expected image")
    };
    for (index, span) in w.document.rich_spans().iter().enumerate() {
        let RichPart::Image(put) = &span.part else {
            panic!("expected image")
        };
        assert_eq!(span.range, index * 7..(index + 1) * 7);
        assert!(Arc::ptr_eq(&put.bytes, &original.bytes));
    }
    let revision = w.document.revision();
    keys(&mut w, "9999P");
    assert_eq!(w.document.revision(), revision);
    assert!(w.message.contains("Prompt is limited"));
}

#[test]
fn branch_navigation_restores_metadata_and_plain_documents_reject_rich_replacement() {
    let first = RichText::image(image("[image]", 1)).unwrap();
    let second = RichText::image(image("[image]", 9)).unwrap();
    let mut plain = Document::from_text(first.text());
    assert!(
        plain
            .replace_rich(0..plain.len(), first.clone(), 0, 0)
            .is_err()
    );
    assert_eq!(plain.history_len(), 1);
    assert!(!plain.rich_content().is_rich());

    let mut d = draft(&first);
    let first_branch = d.current_history_id();
    d.undo().unwrap();
    d.replace_rich(0..0, second.clone(), 0, 0).unwrap();
    let second_branch = d.current_history_id();
    d.visit_history(first_branch).unwrap();
    assert_eq!(d.rich_content(), first);
    d.visit_history(second_branch).unwrap();
    assert_eq!(d.rich_content(), second);
    let at = 2;
    assert!(d.rich_slice(at..at + 1).is_err());
    assert!(d.apply(Transaction::replace(at..at, "!"), 0, 0).is_err());
    assert_eq!(d.rich_content(), second);
}
