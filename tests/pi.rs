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
fn pi_focuses_the_prompt_on_open_and_return_without_sending() {
    let (mut w, _) = started();
    let draft = w.active_document_id();
    assert_eq!(w.pane_count(), 2);
    assert!(keys(&mut w, "iparked draft\x1b").is_none());
    assert_eq!(w.document.snapshot().to_string(), "parked draft");
    w.handle(Input::Control('c'));
    assert_ne!(w.active_document_id(), draft);
    keys(&mut w, "gT");
    assert_eq!(w.document.snapshot().to_string(), "source");

    assert!(keys(&mut w, ":pi\n").is_none());
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.document.snapshot().to_string(), "parked draft");
    assert_eq!(w.pane_count(), 2);
}

#[test]
fn pi_switch_waits_for_clean_close_and_starts_a_fresh_draft_in_the_same_panes() {
    let (mut w, old) = started();
    let draft = w.active_document_id();
    keys(&mut w, "iold unsent text\x1b");
    assert!(matches!(
        keys(&mut w, ":pisessions\n"),
        Some(Effect::Picker(_))
    ));
    w.handle(Input::Control('c'));
    assert!(keys(&mut w, ":pi next-session\n").is_none());
    assert!(w.message.contains("Send or clear"));
    assert_eq!(w.document.snapshot().to_string(), "old unsent text");
    keys(&mut w, "dd");

    let Some(Effect::Pi(PiRequest::Switch(target))) = keys(&mut w, ":pi next-session\n") else {
        panic!("expected a guarded switch: {}", w.message);
    };
    w.finish_pi(PiUpdate {
        generation: old,
        event: PiEvent::Ready,
    }); // Old readiness cannot unlock the handoff.
    assert!(keys(&mut w, ":pi other-session\n").is_none());
    assert!(w.message.contains("Wait for Pi"));
    assert!(keys(&mut w, "\x13").is_none());
    let Some(PiRequest::Open {
        generation,
        session,
        ..
    }) = w.finish_pi(PiUpdate {
        generation: old,
        event: PiEvent::SwitchClosed(target),
    })
    else {
        panic!("expected the target to open after close: {}", w.message);
    };
    assert_ne!(generation, old);
    assert_eq!(session.as_deref(), Some("next-session"));
    w.finish_pi(PiUpdate {
        generation: old,
        event: PiEvent::Ended(Some("stale".into())),
    });
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.pane_count(), 2);
    keys(&mut w, "u");
    assert!(
        w.document.is_empty(),
        "undo cannot resurrect another session's draft"
    );
    expect_send(&mut w, "inew text\x13", "new text");
}

#[test]
fn refused_switch_keeps_pi_attached_and_a_new_draft_cancels_the_handoff() {
    let (mut w, generation) = started();
    let Some(Effect::Pi(PiRequest::Switch(_))) = keys(&mut w, ":pi unavailable\n") else {
        panic!("expected a switch");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::SwitchRefused {
            reason: "Unavailable".into(),
            busy: false,
        },
    });
    assert_eq!(w.message, "Unavailable");
    let Some(Effect::Pi(PiRequest::Switch(target))) = keys(&mut w, ":pi next\n") else {
        panic!("expected a switch");
    };
    keys(&mut w, "ikeep this\x1b");
    assert!(
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SwitchClosed(target)
        })
        .is_none()
    );
    assert!(w.message.contains("draft was kept"));
    assert_eq!(w.document.snapshot().to_string(), "keep this");
    assert!(keys(&mut w, "\x13").is_none());
    assert!(w.message.contains("disconnected"));
}

#[test]
fn pi_shortcut_popup_teaches_equivalent_commands_but_not_keys_or_refusals() {
    let (mut w, generation) = started();
    assert_eq!(
        w.take_shortcut_tip(),
        Some("Tip: Space pp starts Pi or focuses its prompt")
    );
    assert!(matches!(
        keys(&mut w, ":pitools\n"),
        Some(Effect::Pi(PiRequest::Tools(None)))
    ));
    assert_eq!(
        w.take_shortcut_tip(),
        Some("Tip: Space pt cycles Pi tool display")
    );
    assert!(matches!(
        keys(&mut w, " pt"),
        Some(Effect::Pi(PiRequest::Tools(None)))
    ));
    assert_eq!(w.take_shortcut_tip(), None);
    assert!(matches!(
        keys(&mut w, "@:"),
        Some(Effect::Pi(PiRequest::Tools(None)))
    ));
    assert_eq!(w.take_shortcut_tip(), None);

    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Busy,
    });
    assert!(keys(&mut w, ":pimodel\n").is_none());
    assert!(w.message.contains("idle Pi session"));
    assert_eq!(w.take_shortcut_tip(), None);
    assert!(matches!(
        keys(&mut w, ":piabort\n"),
        Some(Effect::Pi(PiRequest::Abort))
    ));
    assert_eq!(
        w.take_shortcut_tip(),
        Some("Tip: Space pa in Normal mode aborts the Pi turn")
    );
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
