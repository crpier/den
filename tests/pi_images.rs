use std::io;

use den::{
    document::{Document, ImageReference, RichPart},
    editing::Input,
    workspace::{Effect, ImageRequest, ImageSource, PiEvent, PiRequest, PiUpdate, Workspace},
};

fn keys(workspace: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut result = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            c => Input::Char(c),
        };
        if let Some(effect) = workspace.handle(input) {
            assert!(result.replace(effect).is_none());
        }
    }
    result
}

fn started() -> Workspace {
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(80, 24);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, ":pi\n") else {
        panic!("expected a Pi open request: {}", w.message);
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    w
}

fn image_request(w: &mut Workspace, keys_to_press: &str) -> ImageRequest {
    let Some(Effect::AttachImage(request)) = keys(w, keys_to_press) else {
        panic!("expected image read: {}", w.message);
    };
    request
}

fn mock_image(name: &str, data: u8) -> ImageReference {
    // Frontends validate and decode before completing the request. The public
    // workspace only consumes the resulting immutable rich snapshot.
    ImageReference {
        label: format!("[Image: {name}]").into(),
        bytes: vec![data; 3].into(),
        mime_type: "image/png".into(),
        filename: Some(name.into()),
        pixel_size: Some((20, 10)),
    }
}

#[test]
fn attachment_order_motion_preview_and_undo_follow_the_shared_editor() {
    let mut w = started();
    assert!(keys(&mut w, "iα text\nend\x1bgg0").is_none());
    let first = image_request(&mut w, "  v");
    assert!(matches!(first.source, ImageSource::Clipboard));
    assert!(w.handle(Input::Control('y')).is_none());
    assert!(w.message.contains("Wait for the image attachment"));
    assert!(w.finish_pi_image(first.id, Ok(mock_image("a.png", 1))));
    let second = image_request(&mut w, ":piattach screen shot.jpg\n");
    assert!(
        matches!(&second.source, ImageSource::File(path) if path.is_absolute()
        && path.ends_with("screen shot.jpg"))
    );
    assert!(w.finish_pi_image(second.id, Ok(mock_image("screen shot.jpg", 2))));
    let draft = w.document.rich_content();
    assert_eq!(
        draft.text(),
        "[Image: a.png][Image: screen shot.jpg]α text\nend"
    );
    assert_eq!(draft.spans().len(), 2);
    let (RichPart::Image(a), RichPart::Image(b)) = (&draft.spans()[0].part, &draft.spans()[1].part)
    else {
        panic!("attachments must be real rich parts");
    };
    assert_eq!(a.bytes.as_ref(), [1, 1, 1]);
    assert_eq!(b.bytes.as_ref(), [2, 2, 2]);
    assert_eq!(w.view.cursor, draft.spans()[1].range.start);
    keys(&mut w, "[i");
    assert_eq!(w.view.cursor, draft.spans()[0].range.start);
    keys(&mut w, "]i");
    let caret = w.view.cursor;
    assert_eq!(caret, draft.spans()[1].range.start);
    assert!(keys(&mut w, "K").is_none());
    assert_eq!(w.pi_image_preview(), Some(b));
    keys(&mut w, "x\x1b");
    assert_eq!(w.pi_image_preview(), None);
    assert_eq!(w.view.cursor, caret);
    assert_eq!(w.document.rich_content(), draft);
    keys(&mut w, "x");
    assert_eq!(w.document.rich_spans().len(), 1);
    assert_eq!(
        w.document.snapshot().to_string(),
        "[Image: a.png]α text\nend"
    );
    keys(&mut w, "u");
    assert_eq!(w.document.rich_content(), draft);
    keys(&mut w, "G$K");
    assert!(w.pi_image_preview().is_none());
}

#[test]
fn wrong_origin_failed_read_and_plain_buffers_are_not_modified() {
    let mut plain = Workspace::new(Document::from_text("plain"));
    assert!(keys(&mut plain, "  v").is_none());
    assert!(plain.message.contains("Focus the Pi draft"));
    let mut w = started();
    keys(&mut w, "ikeep\x1b");
    let caret = w.view.cursor;
    let request = image_request(&mut w, ":pipaste\n");
    assert!(!w.finish_pi_image(request.id + 1, Ok(mock_image("unrelated", 1))));
    assert!(!w.finish_pi_image(request.id, Err(io::Error::other("clipboard has no image"))));
    assert!(w.message.contains("clipboard has no image"));
    assert_eq!(w.view.cursor, caret);
    assert_eq!(w.document.snapshot().to_string(), "keep");
    let request = image_request(&mut w, "  v");
    keys(&mut w, "hl");
    assert_eq!(w.view.cursor, caret);
    assert!(!w.finish_pi_image(request.id, Ok(mock_image("stale", 1))));
    assert!(w.document.rich_spans().is_empty());
    assert_eq!(w.document.snapshot().to_string(), "keep");
}

#[test]
fn attachment_prompt_uses_path_completion_and_tab_does_not_read_the_image() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("screen shot.png");
    std::fs::write(&file, b"fixture placeholder").unwrap();
    let mut w = started();
    assert!(keys(&mut w, "  o").is_none());
    assert_eq!(w.prompt().unwrap().text, "piattach ");
    keys(&mut w, &format!("{}/scr", temp.path().display()));
    let completion = w.next_prompt_path_completion().unwrap();
    w.finish_completion(completion.run());
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(
        w.prompt().unwrap().text,
        format!("piattach {}", file.display())
    );
    assert!(w.document.rich_spans().is_empty());
    let request = image_request(&mut w, "\n");
    assert!(matches!(request.source, ImageSource::File(path) if path == file));
}
