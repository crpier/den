use den::{
    document::Document,
    editing::Input,
    workspace::{Effect, PiAction, PiEvent, PiRequest, PiUpdate, Workspace},
};

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x13' => Input::Control('s'),
            c => Input::Char(c),
        };
        if let Some(next) = w.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn started() -> (Workspace, u64) {
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(100, 30);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, ":pi\n") else {
        panic!("expected Pi open: {}", w.message);
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    (w, generation)
}

fn expect_send(w: &mut Workspace, sequence: &str, expected: &str) {
    let Some(Effect::Pi(PiRequest::Send(text))) = keys(w, sequence) else {
        panic!("expected Pi send: {}", w.message);
    };
    assert_eq!(text, expected);
}

#[test]
fn accepted_draft_clears_after_tab_close_but_does_not_clear_new_edits() {
    for edit_during_submission in [false, true] {
        let (mut w, generation) = started();
        expect_send(&mut w, "\noriginal\x13", "original");
        keys(&mut w, ":tabclose\n");
        assert_eq!(w.tab_count(), 1);
        assert_eq!(w.document.snapshot().to_string(), "source");
        if edit_during_submission {
            keys(&mut w, ":piprompt\n-new\x1b");
        }
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Accepted,
        });
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Ready,
        });
        keys(&mut w, ":piprompt\n");
        assert_eq!(
            w.document.snapshot().to_string(),
            if edit_during_submission {
                "original-new"
            } else {
                ""
            }
        );
    }
}

#[test]
fn ordinary_quit_waits_for_pi_and_rechecks_edits_after_shutdown() {
    let (mut w, generation) = started();
    keys(&mut w, ":qa\n");
    assert!(!w.should_quit);
    assert!(matches!(w.take_pi_quit_request(), Some(PiRequest::Quit)));
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Busy,
    });
    keys(&mut w, ":qa\n");
    assert!(!w.should_quit);
    assert!(w.take_pi_quit_request().is_none());

    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    keys(&mut w, ":qa\n");
    assert!(matches!(w.take_pi_quit_request(), Some(PiRequest::Quit)));
    keys(&mut w, "gTi!\x1b");
    assert!(w.document.is_dirty());
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ended(None),
    });
    assert!(!w.should_quit);
    assert!(w.message.contains("Unsaved changes"));
}

#[test]
fn failed_submission_preserves_draft_and_only_retries_explicitly() {
    let (mut w, generation) = started();
    expect_send(&mut w, "\ntext\x13", "text");
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::DispatchFailed(PiAction::Send("text".into())),
    });
    expect_send(&mut w, "\n\x13", "text");
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Rejected("no model".into()),
    });
    assert!(
        keys(&mut w, "\n\x13").is_none(),
        "rejection is not an idle signal"
    );
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    expect_send(&mut w, "\x13", "text");
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ended(Some("Pi disconnected".into())),
    });
    assert!(keys(&mut w, "\n\x13").is_none());
    assert_eq!(w.document.snapshot().to_string(), "text");
    keys(&mut w, "\x1b:qa\n");
    assert!(!w.should_quit);
    assert!(w.message.contains("Unsent Pi draft"));
}
