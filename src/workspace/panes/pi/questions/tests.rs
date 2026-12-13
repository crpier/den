use super::*;
use crate::{
    document::Document,
    workspace::{PiEvent, PiUpdate},
};

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x03' => Input::Control('c'),
            '\x19' => Input::Control('y'),
            ch => Input::Char(ch),
        };
        if let Some(next) = w.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn started() -> (Workspace, u64) {
    let mut w = Workspace::new(Document::from_text("source text\nsecond line"));
    w.layout_panes(90, 30);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, "  p") else {
        panic!("expected Pi open: {}", w.message);
    };
    update(&mut w, generation, PiEvent::Ready);
    (w, generation)
}

fn update(w: &mut Workspace, generation: u64, event: PiEvent) {
    assert!(w.finish_pi(PiUpdate { generation, event }).is_none());
}

fn ask(w: &mut Workspace, generation: u64, sequence: u64, kind: PiQuestionKind) {
    update(
        w,
        generation,
        PiEvent::Question(PiQuestion {
            sequence,
            kind,
            title: "Extension question".into(),
        }),
    );
}

fn closed(w: &mut Workspace, generation: u64, sequence: u64, timed_out: bool) {
    update(
        w,
        generation,
        PiEvent::QuestionClosed {
            sequence,
            timed_out,
        },
    );
}

fn answer(effect: Option<Effect>, generation: u64, sequence: u64, expected: PiAnswer) {
    let Some(Effect::Pi(PiRequest::Reply(reply))) = effect else {
        panic!("expected Pi question reply")
    };
    assert_eq!((reply.generation, reply.sequence), (generation, sequence));
    assert_eq!(reply.answer, expected);
}

#[test]
fn background_question_is_once_and_leaves_the_other_tabs_editing_context_intact() {
    let (mut w, generation) = started();
    let draft = w.active_document_id();
    keys(&mut w, "iunsent\x1bgTGoedited");
    let source = w.active_document_id();
    let pane = w.active_pane();
    let cursor = w.view.cursor;
    let editing_revision = w.document.revision();
    ask(
        &mut w,
        generation,
        4,
        PiQuestionKind::Editor {
            prefill: "first\nsecond".into(),
        },
    );
    assert_eq!(w.pi_question_input_sequence(), None);
    assert_eq!(w.take_pi_question_toast(), Some((generation, 4)));
    assert_eq!(w.take_pi_question_toast(), None);
    assert!(w.pi_status_entries().next().is_none());
    assert_eq!(w.view.cursor, cursor);
    assert!(matches!(w.modal.mode(), Mode::Insert));
    assert_eq!(w.document.revision(), editing_revision);

    keys(&mut w, "!\x1b");
    let origin = (w.document.revision(), w.view.cursor, w.view.top_line);
    keys(&mut w, "  q");
    assert_eq!(w.pi_question_input_sequence(), Some(4));
    assert!(!w.pi_question_toast_is_current(generation, 4));
    answer(
        keys(&mut w, "\x1bGA\nthird\x19"),
        generation,
        4,
        PiAnswer::Text("first\nsecond\nthird".into()),
    );
    closed(&mut w, generation, 4, false);
    assert_eq!(w.pi_question_input_sequence(), None);
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.active_pane(), pane);
    assert_eq!(
        (w.document.revision(), w.view.cursor, w.view.top_line),
        origin
    );
    assert_eq!(
        w.document.snapshot().to_string(),
        "source text\nsecond line\nedited!"
    );
    keys(&mut w, "  p");
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.document.snapshot().to_string(), "unsent");
    assert_eq!(w.tab_count(), 2);
    assert_eq!(w.pane_count(), 2);
}

#[test]
fn all_question_modes_use_an_explicit_answer_and_keep_the_draft() {
    let (mut w, generation) = started();
    keys(&mut w, "iunsent\x1b");
    ask(
        &mut w,
        generation,
        1,
        PiQuestionKind::Select(vec!["One".into(), "Two".into()]),
    );
    assert_eq!(w.picker().unwrap().len(), 2);
    w.handle(Input::Down);
    answer(w.handle(Input::Enter), generation, 1, PiAnswer::Choice(1));
    assert!(w.picker().is_none());
    closed(&mut w, generation, 1, false);

    ask(
        &mut w,
        generation,
        2,
        PiQuestionKind::Confirm {
            message: "Details".into(),
        },
    );
    assert_eq!(w.pi_question_input_sequence(), Some(2));
    assert!(w.handle(Input::Enter).is_none());
    answer(keys(&mut w, "n"), generation, 2, PiAnswer::Confirmed(false));
    closed(&mut w, generation, 2, false);

    ask(
        &mut w,
        generation,
        3,
        PiQuestionKind::Input {
            placeholder: "Not part of the text".into(),
        },
    );
    assert!(
        matches!(w.pi_question_view(), Some(PiQuestionView::Input { prompt, .. }) if prompt.text.is_empty())
    );
    answer(
        keys(&mut w, "first\x1bA second\n"),
        generation,
        3,
        PiAnswer::Text("first second".into()),
    );
    closed(&mut w, generation, 3, false);

    ask(
        &mut w,
        generation,
        4,
        PiQuestionKind::Select(vec!["Cancel".into()]),
    );
    answer(keys(&mut w, "\x1b"), generation, 4, PiAnswer::Cancelled);
    closed(&mut w, generation, 4, false);
    assert_eq!(w.document.snapshot().to_string(), "unsent");
}

#[test]
fn extension_editor_replies_include_counted_insert_and_open_lines() {
    for (keys_to_reply, expected) in [
        ("\x1b3iX\x19", "XXXFixture prefill"),
        ("\x1b3oX\x19", "Fixture prefill\nX\nX\nX"),
        ("\x1b3O\x19", "\n\n\nFixture prefill"),
    ] {
        let (mut w, generation) = started();
        ask(
            &mut w,
            generation,
            1,
            PiQuestionKind::Editor {
                prefill: "Fixture prefill".into(),
            },
        );
        answer(
            keys(&mut w, keys_to_reply),
            generation,
            1,
            PiAnswer::Text(expected.into()),
        );
        assert_eq!(w.pi_question_input_sequence(), None);
        assert!(keys(&mut w, "\x19").is_none());
    }
}

#[test]
fn extension_editor_refuses_an_oversized_counted_reply_and_can_retry() {
    let (mut w, generation) = started();
    ask(
        &mut w,
        generation,
        1,
        PiQuestionKind::Editor {
            prefill: "Fixture prefill".into(),
        },
    );
    keys(&mut w, "\x1b3o");
    let body = "X".repeat(MAX_ANSWER_BYTES / 2);
    assert!(w.handle(Input::Paste(body.clone())).is_none());
    assert!(keys(&mut w, "\x19").is_none());
    assert_eq!(w.pi_question_input_sequence(), Some(1));
    let editor = w.pi_question_focus().1.unwrap();
    assert!(editor.message.contains("64 KiB"));
    assert_eq!(
        editor.document.snapshot().to_string(),
        format!("Fixture prefill\n{body}\n{body}\n{body}")
    );
    answer(
        keys(&mut w, "u3iX\x19"),
        generation,
        1,
        PiAnswer::Text("XXXFixture prefill".into()),
    );
}

#[test]
fn extension_editor_keeps_ordinary_insert_active_when_reply_is_too_long() {
    let (mut w, generation) = started();
    ask(
        &mut w,
        generation,
        1,
        PiQuestionKind::Editor {
            prefill: String::new(),
        },
    );
    let valid_reply = "X".repeat(MAX_ANSWER_BYTES);
    assert!(w.handle(Input::Paste(format!("{valid_reply}!"))).is_none());
    assert!(keys(&mut w, "\x19").is_none());
    let editor = w.pi_question_focus().1.unwrap();
    assert_eq!(editor.modal.mode(), Mode::Insert);
    assert!(editor.message.contains("64 KiB"));
    assert!(w.handle(Input::Backspace).is_none());
    answer(
        keys(&mut w, "\x19"),
        generation,
        1,
        PiAnswer::Text(valid_reply),
    );
}

#[test]
fn extension_editor_does_not_reply_when_the_editor_refuses_the_counted_tail() {
    let (mut w, generation) = started();
    ask(
        &mut w,
        generation,
        1,
        PiQuestionKind::Editor {
            prefill: "Fixture prefill".into(),
        },
    );
    keys(&mut w, "\x1b5002iXY");
    assert!(w.handle(Input::Backspace).is_none());
    assert!(keys(&mut w, "\x19").is_none());
    assert_eq!(w.pi_question_input_sequence(), Some(1));
    let editor = w.pi_question_focus().1.unwrap();
    assert!(editor.message.contains("per-command limit"));
    assert_eq!(editor.document.snapshot().to_string(), "XFixture prefill");
    answer(
        keys(&mut w, "u3iX\x19"),
        generation,
        1,
        PiAnswer::Text("XXXFixture prefill".into()),
    );
}

#[test]
fn extension_input_keeps_the_visible_text_when_counted_insert_overflows() {
    let (mut w, generation) = started();
    ask(
        &mut w,
        generation,
        1,
        PiQuestionKind::Input {
            placeholder: String::new(),
        },
    );
    keys(&mut w, "\x1b3i");
    assert!(
        w.handle(Input::Paste("X".repeat(MAX_ANSWER_BYTES / 2)))
            .is_none()
    );
    assert!(keys(&mut w, "\n").is_none());
    assert_eq!(w.pi_question_input_sequence(), Some(1));
    assert!(
        matches!(w.pi_question_view(), Some(PiQuestionView::Input { prompt, message, .. })
            if prompt.text == "X".repeat(MAX_ANSWER_BYTES) && message.contains("limited"))
    );
    answer(
        keys(&mut w, "u3iX\n"),
        generation,
        1,
        PiAnswer::Text("XXX".into()),
    );
}

#[test]
fn timeout_or_disconnect_discard_the_question_not_the_draft_or_another_overlay() {
    let (mut w, generation) = started();
    keys(&mut w, "idraft");
    ask(
        &mut w,
        generation,
        8,
        PiQuestionKind::Input {
            placeholder: "Before timeout".into(),
        },
    );
    assert_eq!(
        w.pi_question_input_sequence(),
        None,
        "no interruption in Insert"
    );
    keys(&mut w, "\x1b  qnew answer");
    assert_eq!(w.pi_question_input_sequence(), Some(8));
    closed(&mut w, generation, 7, true);
    closed(&mut w, generation - 1, 8, true);
    assert_eq!(w.pi_question_input_sequence(), Some(8));
    closed(&mut w, generation, 8, true);
    assert_eq!(w.pi_question_input_sequence(), None);
    assert!(
        w.pi_status_entries()
            .any(|(_, text)| text == "Question timed out")
    );
    assert_eq!(w.document.snapshot().to_string(), "draft");

    keys(&mut w, ":messages\n");
    ask(
        &mut w,
        generation,
        9,
        PiQuestionKind::Select(vec!["Option".into()]),
    );
    assert_eq!(
        w.pi_question_input_sequence(),
        None,
        "no interruption of :messages"
    );
    assert!(
        w.active_report()
            .unwrap()
            .1
            .iter()
            .any(|entry| entry.contains("Question timed out"))
    );
    keys(&mut w, "\x1b  q");
    assert!(w.picker().is_some());
    update(
        &mut w,
        generation,
        PiEvent::Ended(Some("disconnected".into())),
    );
    assert!(w.picker().is_none());
    assert!(w.pi_status_entries().next().is_none());
    assert_eq!(w.document.snapshot().to_string(), "draft");
}

#[test]
fn failed_dispatch_keeps_the_answer_and_does_not_send_it_automatically() {
    let (mut w, generation) = started();
    ask(
        &mut w,
        generation,
        0,
        PiQuestionKind::Input {
            placeholder: String::new(),
        },
    );
    let Some(Effect::Pi(PiRequest::Reply(reply))) = keys(&mut w, "keep this\n") else {
        panic!("expected a reply attempt")
    };
    assert_eq!(w.pi_question_input_sequence(), None);
    update(
        &mut w,
        generation,
        PiEvent::DispatchFailed(crate::workspace::PiAction::Reply(reply)),
    );
    assert!(
        matches!(w.pi_question_view(), Some(PiQuestionView::Input { prompt, .. }) if prompt.text == "keep this")
    );
    answer(
        keys(&mut w, "\n"),
        generation,
        0,
        PiAnswer::Text("keep this".into()),
    );
}

#[test]
fn notification_history_and_keyed_status_are_independent_and_tab_local() {
    let (mut w, generation) = started();
    keys(&mut w, "gT");
    update(
        &mut w,
        generation,
        PiEvent::Feedback {
            level: PiNoticeLevel::Error,
            message: "Extension failed".into(),
        },
    );
    update(
        &mut w,
        generation,
        PiEvent::ExtensionStatus {
            key: "one".into(),
            text: Some("first".into()),
        },
    );
    update(
        &mut w,
        generation,
        PiEvent::ExtensionStatus {
            key: "two".into(),
            text: Some("second".into()),
        },
    );
    update(
        &mut w,
        generation,
        PiEvent::ExtensionStatus {
            key: "one".into(),
            text: None,
        },
    );
    assert!(
        w.take_feedback().is_empty(),
        "ordinary Pi feedback does not make a global toast"
    );
    assert!(w.pi_status_entries().next().is_none());
    keys(&mut w, ":messages\n");
    let (_, entries, _) = w.active_report().unwrap();
    assert!(
        entries
            .iter()
            .any(|text| text == "Pi error: Extension failed")
    );
    keys(&mut w, "\x1b  p");
    assert!(w.pi_status_entries().any(|(_, text)| text == "second"));
    assert!(!w.pi_status_entries().any(|(_, text)| text == "first"));
    update(
        &mut w,
        generation,
        PiEvent::ExtensionStatus {
            key: "two".into(),
            text: None,
        },
    );
    assert!(!w.pi_status_entries().any(|(_, text)| text == "second"));
}
