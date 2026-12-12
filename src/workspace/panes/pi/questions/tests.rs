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
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, " pp") else {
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
    keys(&mut w, " pq");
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
    keys(&mut w, " pp");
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
    keys(&mut w, "\x1b pqnew answer");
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
    keys(&mut w, "\x1b pq");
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
    keys(&mut w, "\x1b pp");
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
