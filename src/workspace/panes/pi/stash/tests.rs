use super::*;
use crate::{
    document::{Document, ImageReference, RichPart, RichSpan, RichText},
    editing::Input,
    workspace::Effect,
};
use std::sync::Arc;

fn input(w: &mut Workspace, input: Input) {
    let mut effect = w.handle(input);
    while let Some(pending) = effect {
        let Effect::Picker(request) = pending else {
            panic!("a stash or put must not send a Pi request");
        };
        effect = w.finish_picker(request.run());
    }
}

fn keys(w: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        input(w, Input::Char(key));
    }
}

#[test]
fn stash_uses_first_free_register_and_survives_replacing_the_draft() {
    let text = "draft first line\nsecond line\n";
    let mut w = Workspace::new(Document::from_pi_draft(text));
    let id = w.active_document_id();
    w.pi.draft = Some(id);
    w.pi.state = State::Running;
    let a = RegisterName::parse('a');
    let b = RegisterName::parse('b');
    w.registers.write(
        a,
        RegisterValue::new("already in a", RegisterKind::Characterwise),
        true,
    );

    keys(&mut w, "  z");
    assert!(matches!(w.pi.state, State::Running));
    assert!(w.document.is_empty());
    assert_eq!(w.registers.get(a).unwrap().text(), "already in a");
    assert_eq!(w.registers.get(b).unwrap().text(), text);
    keys(&mut w, "u");
    assert_eq!(w.document.snapshot().to_string(), text);
    keys(&mut w, ":pistash");
    input(&mut w, Input::Enter);
    assert!(w.document.is_empty());
    assert_eq!(
        w.registers.get(RegisterName::parse('c')).unwrap().text(),
        text
    );

    // The session switch replaces the draft buffer's text/history; the
    // same process still owns the registers independently of the draft.
    w.replace_pi_draft(RegisterValue::new("", RegisterKind::Characterwise));
    keys(&mut w, "s\"");
    input(&mut w, Input::Control('t'));
    input(&mut w, Input::Control('t'));
    input(&mut w, Input::Paste("[b]".into()));
    assert_eq!(w.picker().unwrap().len(), 1);
    input(&mut w, Input::Enter);
    assert_eq!(w.document.snapshot().to_string(), text);
    assert_eq!(w.registers.get(b).unwrap().text(), text);
}

#[test]
fn stash_preserves_the_draft_when_named_registers_are_full() {
    let mut w = Workspace::new(Document::from_pi_draft("do not lose this draft"));
    for letter in 'a'..='z' {
        w.registers.write(
            RegisterName::parse(letter),
            RegisterValue::new(&letter.to_string(), RegisterKind::Characterwise),
            true,
        );
    }
    let revision = w.document.revision();
    keys(&mut w, "  z");
    assert_eq!(w.document.revision(), revision);
    assert_eq!(w.document.snapshot().to_string(), "do not lose this draft");
    assert!(w.message.contains("All named registers are occupied"));
    for letter in 'a'..='z' {
        assert_eq!(
            w.registers.get(RegisterName::parse(letter)).unwrap().text(),
            letter.to_string()
        );
    }
    assert_eq!(w.registers.get(None).unwrap().text(), "z");
}

#[test]
fn stashing_mixed_content_preserves_annotations_and_images_without_sending() {
    let mut w = Workspace::new(Document::from_pi_draft(""));
    w.pi.draft = Some(w.active_document_id());
    let checkout = tempfile::tempdir().unwrap();
    assert!(matches!(
        w.start_pi(checkout.path().to_owned(), Some("session-a".into()), false),
        Some(super::super::PiRequest::Open { .. })
    ));
    let text = "intro\nquoted source\nImage.png";
    let quote = text.find("quoted").unwrap();
    let image = text.find("Image.png").unwrap();
    let draft = RichText::new(
        text,
        vec![
            RichSpan {
                range: quote..image - 1,
                part: RichPart::Annotation {
                    label: "src/lib.rs:3".into(),
                },
            },
            RichSpan {
                range: image..text.len(),
                part: RichPart::Image(ImageReference {
                    label: "Image.png".into(),
                    bytes: Arc::from([1, 2, 3]),
                    mime_type: "image/png".into(),
                    filename: Some("Image.png".into()),
                    pixel_size: None,
                }),
            },
        ],
    )
    .unwrap();
    w.document.replace_rich(0..0, draft.clone(), 0, 0).unwrap();
    keys(&mut w, "  z");
    assert!(w.document.rich_spans().is_empty());
    assert_eq!(
        w.registers.get(RegisterName::parse('a')).unwrap().content(),
        &draft
    );
    assert!(matches!(
        w.start_pi(checkout.path().to_owned(), Some("session-b".into()), false),
        Some(super::super::PiRequest::Open { .. })
    ));
    keys(&mut w, "s\"");
    input(&mut w, Input::Down); // [a] rather than its unnamed alias
    input(&mut w, Input::Enter);
    assert_eq!(w.document.rich_content(), draft);
    assert!(w.picker().is_none());
}

#[test]
fn stash_does_not_copy_an_unacknowledged_send() {
    let mut w = Workspace::new(Document::from_pi_draft(
        "already sent, awaiting acknowledgement",
    ));
    w.pi.draft = Some(w.active_document_id());
    w.pi.state = State::Idle;
    assert!(matches!(
        w.send_pi_prompt(false),
        Some(Effect::Pi(super::super::PiRequest::Deliver(_)))
    ));
    keys(&mut w, "  z");
    assert!(w.registers.get(None).is_none());
    assert_eq!(
        w.document.snapshot().to_string(),
        "already sent, awaiting acknowledgement"
    );
}
