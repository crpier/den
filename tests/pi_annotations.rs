use std::{fs, sync::Arc};

use den::{
    document::{Document, ImageReference, RichPart, RichText},
    editing::Input,
    workspace::{Effect, PiEvent, PiRequest, PiUpdate, Workspace},
};

fn keys(w: &mut Workspace, sequence: &str) {
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            c => Input::Char(c),
        };
        assert!(w.handle(input).is_none(), "unexpected effect from {key:?}");
    }
}

fn draft() -> Workspace {
    open_pi("original\nsecond")
}

fn open_pi(source: &str) -> Workspace {
    let mut w = Workspace::new(Document::from_text(source));
    attach_pi(&mut w);
    w
}

fn attach_pi(w: &mut Workspace) {
    w.layout_panes(64, 24);
    keys(w, "  ");
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = w.handle(Input::Char('p')) else {
        panic!("expected a Pi open request");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
}

fn annotate(w: &mut Workspace) {
    keys(w, "gTggccunsaved\x1bggVj  a");
    assert_eq!(w.document.snapshot().to_string(), "unsaved\nsecond");
    assert!(w.view.selection.is_none());
    keys(w, ":pi\n");
}

#[test]
fn annotation_appends_to_mixed_draft_without_destroying_undo() {
    let mut w = draft();
    keys(&mut w, "ikeep this\n\x1b");
    let image = ImageReference {
        label: "[image]".into(),
        bytes: Arc::from([1, 2, 3]),
        mime_type: "image/png".into(),
        filename: None,
        pixel_size: None,
    };
    let start = w.document.len();
    w.document
        .replace_rich(
            start..start,
            RichText::image(image.clone()).unwrap(),
            start,
            start,
        )
        .unwrap();
    let previous = w.document.rich_content();
    annotate(&mut w);
    let captured = w.document.rich_content();
    assert_eq!(captured.spans()[0].part, RichPart::Image(image));
    let span = &captured.spans()[1];
    assert!(
        matches!(&span.part, RichPart::Annotation { label } if label.as_ref() == "Selected text:1")
    );
    assert_eq!(
        &captured.text()[span.range.clone()],
        "Annotation from Selected text:1:\n\n~~~\nunsaved\nsecond\n~~~"
    );
    assert_eq!(w.document.line_count(), 5);
    keys(&mut w, "u");
    assert_eq!(w.document.rich_content(), previous);
    assert!(w.handle(Input::Control('r')).is_none());
    assert_eq!(w.document.rich_content(), captured);
}

#[test]
fn full_multibyte_annotation_can_fill_the_pi_draft_exactly() {
    const LIMIT: usize = 8 * 1024;
    let source = "café 🦀";
    let mut w = open_pi(source);
    let quote = format!("Annotation from Selected text:1:\n\n~~~\n{source}\n~~~\n");
    let prefix = format!(
        "é{}",
        "x".repeat(LIMIT - "é".len() - "\n\n".len() - quote.len())
    );
    keys(&mut w, "i");
    assert!(w.handle(Input::Paste(prefix.clone())).is_none());
    keys(&mut w, "\x1bgTggV  a");
    assert_eq!(w.message, "Annotation added to the Pi draft; nothing sent");
    assert_eq!(w.document.snapshot().to_string(), source);
    keys(&mut w, ":pi\n");
    let content = w.document.rich_content();
    assert_eq!(content.text(), format!("{prefix}\n\n{quote}"));
    assert_eq!(content.text().len(), LIMIT);
    assert_eq!(content.spans()[0].range, prefix.len() + 2..LIMIT - 1);
}

#[test]
fn oversized_utf8_file_quote_references_the_last_selected_line() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("doc.md");
    let line = "多".repeat(4000);
    for (source, selection, last) in [
        (line.clone(), "ggV  a", 1),
        (format!("first\n{line}\n"), "ggV2G  a", 2),
        (format!("first\r\n{line}\r\n"), "ggV2G  a", 2),
    ] {
        fs::write(&path, &source).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        attach_pi(&mut w);
        keys(&mut w, "gt");
        keys(&mut w, selection);
        assert!(w.confirmation_owns_input());
        keys(&mut w, "r");
        assert_eq!(w.message, "Annotation added to the Pi draft; nothing sent");
        assert_eq!(w.document.snapshot().to_string(), source);
        keys(&mut w, ":pi\n");
        assert_eq!(
            w.document.snapshot().to_string(),
            format!("File: {}:1-{last}\n", path.display())
        );
    }
}

#[test]
fn collapsed_annotation_is_one_stop_and_round_trips_as_a_characterwise_unit() {
    let mut w = draft();
    keys(&mut w, "iab\x1b");
    annotate(&mut w);
    let original = w.document.rich_content();
    let span = original.spans()[0].range.clone();
    keys(&mut w, "ggjj");
    assert_eq!(w.view.cursor, span.start);
    let line = w.cursor_line();
    assert_eq!(w.document.lines_touched(span.clone()), line..=line);
    let next = w.document.line_start(line + 1);
    assert_eq!(w.document.lines_touched(span.start..next), line..=line);
    assert_eq!(w.document.lines_touched(next..next), line + 1..=line + 1);
    keys(&mut w, "l$^g_");
    assert_eq!(w.view.cursor, span.start);
    keys(&mut w, "j");
    assert_eq!(w.view.cursor, w.document.len());
    keys(&mut w, "kv\"ay");
    keys(&mut w, "dd");
    assert_eq!(w.document.snapshot().to_string(), "ab\n\n");
    keys(&mut w, "ugg0\"ap");
    let updated = w.document.rich_content();
    assert_eq!(updated.spans().len(), 2);
    let copy = &updated.spans()[0];
    assert_eq!(&updated.text()[copy.range.clone()], &original.text()[span]);
    assert!(updated.text().starts_with("a\nAnnotation from"));
    assert!(updated.text()[copy.range.end..].starts_with("\nb\n"));
    keys(&mut w, "u");
    assert_eq!(w.document.rich_content(), original);
}

#[test]
fn oversized_edit_cannot_replace_the_quote_but_can_be_discarded() {
    let mut w = draft();
    annotate(&mut w);
    let captured = w.document.rich_content();
    keys(&mut w, "ggKKggVGc");
    assert!(w.handle(Input::Paste("🦀".repeat(2048))).is_none());
    keys(&mut w, "\x1b\x1b");
    assert_eq!(w.document.rich_content(), captured);
    assert!(w.handle(Input::Control('y')).is_none());
    assert!(w.handle(Input::Control('c')).is_none());
    keys(&mut w, "dd");
    assert!(w.document.rich_spans().is_empty());
}

#[test]
fn peek_and_edit_quote_stays_local_until_explicit_submission() {
    let mut w = draft();
    annotate(&mut w);
    let captured = w.document.rich_content();
    assert_eq!(
        captured.text(),
        "Annotation from Selected text:1:\n\n~~~\nunsaved\nsecond\n~~~\n"
    );
    keys(&mut w, "ggKdd"); // The first K peeks without editing the draft.
    for send in [
        Input::Control('y'),
        Input::Control('g'),
        Input::Control('\r'),
    ] {
        assert!(w.handle(send).is_none());
    }
    assert_eq!(w.document.rich_content(), captured);
    keys(&mut w, "KggVGc~~~~~\nchanged\x1b");
    assert!(w.handle(Input::Control('y')).is_none());
    assert_eq!(w.document.rich_content(), captured);
    keys(&mut w, "\x1b");
    assert!(
        w.document
            .snapshot()
            .to_string()
            .contains("\n~~~~~~\n~~~~~\nchanged\n~~~~~~\n")
    );
    assert_eq!(w.view.cursor, captured.spans()[0].range.start);
    keys(&mut w, "u");
    assert_eq!(w.document.rich_content(), captured);
    keys(&mut w, "KKggVGd\x1b");
    assert_eq!(w.document.rich_spans().len(), 1);
    assert!(
        w.document
            .snapshot()
            .to_string()
            .ends_with("\n~~~\n\n~~~\n")
    );
    keys(&mut w, "gT");
    assert_eq!(w.document.snapshot().to_string(), "unsaved\nsecond");
    keys(&mut w, ":pi\n");
    let outgoing = w.document.snapshot().to_string();
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = w.handle(Input::Control('y')) else {
        panic!("expected one explicit submission: {}", w.message);
    };
    assert_eq!(submission.message.text(), outgoing);
}
