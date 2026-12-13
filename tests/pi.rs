use den::{
    document::Document,
    editing::Input,
    workspace::{
        Effect, PiAction, PiDelivery, PiDeliveryKind, PiEvent, PiRequest, PiSavedSession, PiUpdate,
        Workspace,
    },
};

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x07' => Input::Control('g'),
            '\x13' => Input::Control('s'),
            '\x19' => Input::Control('y'),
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

fn expect_send(w: &mut Workspace, sequence: &str, expected: &str) -> PiDelivery {
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = keys(w, sequence) else {
        panic!("expected Pi send: {}", w.message);
    };
    assert_eq!(submission.kind, PiDeliveryKind::Prompt);
    assert_eq!(submission.message.text(), expected);
    submission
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

    let Some(Effect::Pi(PiRequest::Switch(target))) = keys(&mut w, ":pi next-session\n") else {
        panic!("expected a guarded switch: {}", w.message);
    };
    w.finish_pi(PiUpdate {
        generation: old,
        event: PiEvent::Ready,
    }); // Old readiness cannot unlock the handoff.
    assert!(keys(&mut w, ":pi other-session\n").is_none());
    assert!(w.message.contains("Wait for Pi"));
    assert!(keys(&mut w, "\x19").is_none());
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
    expect_send(&mut w, "inew text\x19", "new text");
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
    assert!(keys(&mut w, "\x19").is_none());
    assert!(w.message.contains("disconnected"));
}

#[test]
fn pi_queues_follow_ups_one_at_a_time_after_settlement_and_keeps_new_draft() {
    let (mut w, generation) = started();
    let event = |w: &mut Workspace, event| w.finish_pi(PiUpdate { generation, event });
    assert!(keys(&mut w, "ifirst\x13").is_none());
    assert!(w.message.contains("memory only"));
    event(&mut w, PiEvent::Busy);
    assert!(keys(&mut w, " second\x19").is_none());
    assert!(w.message.contains("queued in Den"));
    assert!(w.document.is_empty());
    assert!(keys(&mut w, "ithird").is_none());
    assert!(w.handle(Input::Control('\r')).is_none());
    assert!(keys(&mut w, "inot submitted\x1b").is_none());
    assert!(keys(&mut w, ":pi other\n").is_none());
    assert!(keys(&mut w, ":piclose\n").is_none());
    assert!(matches!(
        keys(&mut w, ":piabort\n"),
        Some(Effect::Pi(PiRequest::Abort))
    ));

    let Some(PiRequest::Deliver(first)) = event(&mut w, PiEvent::Ready) else {
        panic!("expected queued message");
    };
    assert!(
        event(&mut w, PiEvent::Ready).is_none(),
        "do not race an acknowledgment"
    );
    assert!(
        event(
            &mut w,
            PiEvent::Delivered {
                id: first.id,
                result: Ok(())
            }
        )
        .is_none()
    );
    let Some(PiRequest::Deliver(second)) = event(&mut w, PiEvent::Ready) else {
        panic!("expected the second queued message");
    };
    assert_ne!(first.id, second.id);
    assert!(
        event(
            &mut w,
            PiEvent::Delivered {
                id: first.id,
                result: Ok(())
            }
        )
        .is_none()
    );
    assert!(
        event(&mut w, PiEvent::Ready).is_none(),
        "old ack must not release this slot"
    );
    event(
        &mut w,
        PiEvent::Delivered {
            id: second.id,
            result: Ok(()),
        },
    );
    assert!(event(&mut w, PiEvent::Ready).is_none());
    assert_eq!(w.document.snapshot().to_string(), "not submitted");
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = w.handle(Input::Control('\r')) else {
        panic!("expected explicit modified Enter send");
    };
    assert_eq!(submission.kind, PiDeliveryKind::Prompt);
    assert_eq!(submission.message.text(), "not submitted");
}

#[test]
fn pi_defers_a_follow_up_only_if_the_busy_race_happened_before_sending() {
    let (mut w, generation) = started();
    let event = |w: &mut Workspace, event| w.finish_pi(PiUpdate { generation, event });
    event(&mut w, PiEvent::Busy);
    assert!(keys(&mut w, "ifirst\x19").is_none());
    assert!(keys(&mut w, "isecond\x19").is_none());
    let Some(PiRequest::Deliver(first)) = event(&mut w, PiEvent::Ready) else {
        panic!("expected first queued message");
    };
    event(&mut w, PiEvent::Busy);
    assert!(event(&mut w, PiEvent::FollowUpDeferred(first.id)).is_none());
    let Some(PiRequest::Deliver(released)) = event(&mut w, PiEvent::Ready) else {
        panic!("expected the deferred message before the second");
    };
    assert_eq!(released.id, first.id);
    event(
        &mut w,
        PiEvent::Delivered {
            id: released.id,
            result: Err("wire rejection".into()),
        },
    );
    let Some(PiRequest::Deliver(second)) = event(&mut w, PiEvent::Ready) else {
        panic!("expected only the second message after the rejection");
    };
    assert_ne!(second.id, first.id);
}

#[test]
fn pi_disconnected_work_never_dispatches_in_a_new_session() {
    let (mut w, old) = started();
    let old_event = |w: &mut Workspace, event| {
        w.finish_pi(PiUpdate {
            generation: old,
            event,
        })
    };
    old_event(&mut w, PiEvent::Busy);
    assert!(keys(&mut w, "iold queue\x19").is_none());
    assert!(old_event(&mut w, PiEvent::Ended(Some("disconnected".into()))).is_none());
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, ":pi new\n") else {
        panic!("expected a new native session");
    };
    assert_ne!(generation, old);
    assert!(old_event(&mut w, PiEvent::Ready).is_none());
    assert!(
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Ready
        })
        .is_none()
    );
    expect_send(&mut w, "inew prompt\x19", "new prompt");
}

#[test]
fn pi_steer_is_immediate_and_rejection_does_not_clear_newer_text() {
    let (mut w, generation) = started();
    let event = |w: &mut Workspace, event| w.finish_pi(PiUpdate { generation, event });
    event(&mut w, PiEvent::Busy);
    let Some(Effect::Pi(PiRequest::Deliver(steer))) = keys(&mut w, "ichange direction\x07") else {
        panic!("expected an immediate steer");
    };
    keys(&mut w, ":piprompt\n and keep this\x1b");
    event(
        &mut w,
        PiEvent::Delivered {
            id: steer.id,
            result: Err("turned idle".into()),
        },
    );
    assert!(w.message.contains("turned idle"));
    assert!(event(&mut w, PiEvent::Ready).is_none());
    assert_eq!(
        w.document.snapshot().to_string(),
        "change direction and keep this"
    );
}

#[test]
fn pi_compaction_waits_for_new_arrivals_during_idle_preflight() {
    let (mut w, generation) = started();
    let event = |w: &mut Workspace, event| w.finish_pi(PiUpdate { generation, event });
    assert!(keys(&mut w, "i").is_none());
    assert!(matches!(
        w.handle(Input::Paste("/compact Keep the tests".into())),
        None | Some(Effect::Pi(PiRequest::DiscoverCommands(_)))
    ));
    let Some(Effect::Pi(PiRequest::CompactCheck { id, since })) = w.handle(Input::Control('y'))
    else {
        panic!("expected compaction preflight");
    };
    assert!(w.document.is_empty());
    assert!(keys(&mut w, "ione more message\x19").is_none());
    let Some(PiRequest::Deliver(message)) = event(
        &mut w,
        PiEvent::CompactChecked {
            id,
            result: Ok(false),
        },
    ) else {
        panic!("new follow-up must go first");
    };
    event(
        &mut w,
        PiEvent::Delivered {
            id: message.id,
            result: Ok(()),
        },
    );
    assert!(
        matches!(event(&mut w, PiEvent::Ready), Some(PiRequest::CompactCheck { id: next, .. }) if next == id)
    );
    let Some(PiRequest::Compact {
        id: next,
        instructions,
        since: next_since,
    }) = event(
        &mut w,
        PiEvent::CompactChecked {
            id,
            result: Ok(false),
        },
    )
    else {
        panic!("compaction runs after the final message");
    };
    assert_eq!(
        (next, instructions.as_str(), next_since),
        (id, "Keep the tests", since)
    );
    w.take_feedback();
    event(
        &mut w,
        PiEvent::CompactFinished {
            id,
            result: Err("Canceled".into()),
        },
    );
    assert!(
        w.take_feedback().is_empty(),
        "the result is not logged again as command feedback"
    );
    assert!(event(&mut w, PiEvent::Ready).is_none());
}

#[test]
fn pi_auto_compaction_satisfies_only_a_request_for_that_work() {
    let (mut w, generation) = started();
    let event = |w: &mut Workspace, event| w.finish_pi(PiUpdate { generation, event });
    event(&mut w, PiEvent::Busy);
    assert!(keys(&mut w, ":picompact\n").is_none());
    event(
        &mut w,
        PiEvent::ContextCompacted {
            estimated: Some(2000),
            window: Some(8000),
            automatic: 1,
        },
    );
    let Some(PiRequest::CompactCheck { id, since: 0 }) = event(&mut w, PiEvent::Ready) else {
        panic!("expected a probe after the run");
    };
    assert!(
        event(
            &mut w,
            PiEvent::CompactChecked {
                id,
                result: Ok(true)
            }
        )
        .is_none()
    );
    assert!(
        w.take_feedback().is_empty(),
        "the result is not logged again as command feedback"
    );
    assert!(matches!(
        keys(&mut w, "  C"),
        Some(Effect::Pi(PiRequest::CompactCheck { since: 1, .. }))
    ));
}

#[test]
fn pi_close_offers_cancel_keep_and_discard_without_sending() {
    let (mut w, generation) = started();
    assert!(keys(&mut w, "iprivate\x1b:piclose\n").is_none());
    assert!(w.confirming_buffer_close());
    assert!(keys(&mut w, "\x1b").is_none());
    assert!(!w.confirming_buffer_close());
    assert!(matches!(
        keys(&mut w, ":piclose\nk"),
        Some(Effect::Pi(PiRequest::Close))
    ));
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ended(None),
    });
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, ":pi\n") else {
        panic!("expected a new session");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    assert_eq!(w.document.snapshot().to_string(), "private");
    assert!(matches!(
        keys(&mut w, ":piclose\nd"),
        Some(Effect::Pi(PiRequest::Close))
    ));
    assert!(w.document.is_empty());
}

#[test]
fn pi_drafts_follow_native_sessions_across_switches_and_id_aliases() {
    let (mut w, generation) = started();
    let switch = |w: &mut Workspace, generation, id: &str| {
        let Some(Effect::Pi(PiRequest::Switch(target))) = keys(w, &format!(":pi {id}\n")) else {
            panic!("expected switch: {}", w.message);
        };
        let Some(PiRequest::Open { generation, .. }) = w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SwitchClosed(target),
        }) else {
            panic!("expected open");
        };
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Ready,
        });
        generation
    };
    let verified = |w: &mut Workspace, generation, id: &str| {
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SessionSaved(PiSavedSession {
                path: format!("/tmp/{id}.jsonl").into(),
                id: id.into(),
            }),
        });
    };
    let a = switch(&mut w, generation, "/tmp/chat-a.jsonl");
    verified(&mut w, a, "chat-a");
    keys(&mut w, "idraft A\x1b");
    let b = switch(&mut w, a, "chat-b");
    verified(&mut w, b, "chat-b");
    assert!(w.document.is_empty());
    keys(&mut w, "idraft B\x1b");
    let a = switch(&mut w, b, "chat-a");
    verified(&mut w, a, "chat-a");
    assert_eq!(w.document.snapshot().to_string(), "draft A");
    let b = switch(&mut w, a, "/tmp/chat-b.jsonl");
    assert!(w.document.is_empty());
    verified(&mut w, b, "chat-b");
    assert_eq!(w.document.snapshot().to_string(), "draft B");
}

#[test]
fn pi_oversized_quote_is_optional_bounded_and_keeps_source_focus() {
    let mut w = Workspace::new(Document::from_text(&"🦀".repeat(3000)));
    w.layout_panes(100, 30);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, ":pi\n") else {
        panic!("expected open");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    assert!(keys(&mut w, "iexisting\x1bgTV  a").is_none());
    assert!(w.confirming_buffer_close());
    keys(&mut w, "\x1b");
    assert!(w.view.selection.is_some());
    assert!(keys(&mut w, "  ae").is_none());
    assert!(w.view.selection.is_none());
    assert_eq!(w.document.len(), 12000);
    keys(&mut w, ":pi\n");
    let draft = w.document.snapshot().to_string();
    assert!(draft.starts_with("existing\n\nAnnotation from"));
    assert!(draft.contains("(excerpt)") && draft.contains("🦀"));
    assert!(draft.ends_with("\n~~~\n") && draft.len() <= 8192);
}

#[test]
fn pi_shortcut_popup_teaches_equivalent_commands_but_not_keys_or_refusals() {
    let (mut w, generation) = started();
    assert_eq!(
        w.take_shortcut_tip(),
        Some("Tip: Space Space p starts Pi or focuses its prompt")
    );
    assert!(matches!(
        keys(&mut w, ":pitools\n"),
        Some(Effect::Pi(PiRequest::Tools(None)))
    ));
    assert_eq!(
        w.take_shortcut_tip(),
        Some("Tip: Space Space t cycles Pi tool display")
    );
    assert!(matches!(
        keys(&mut w, "  t"),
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
        Some("Tip: Space Space a in Normal mode aborts the Pi turn")
    );
}

#[test]
fn accepted_draft_clears_after_tab_close_but_does_not_clear_new_edits() {
    for edit_during_submission in [false, true] {
        let (mut w, generation) = started();
        let submitted = expect_send(&mut w, "\noriginal\x19", "original");
        keys(&mut w, ":tabclose\n");
        assert_eq!(w.tab_count(), 1);
        assert_eq!(w.document.snapshot().to_string(), "source");
        if edit_during_submission {
            keys(&mut w, ":piprompt\n-new\x1b");
        }
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Delivered {
                id: submitted.id,
                result: Ok(()),
            },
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
    let first = expect_send(&mut w, "\ntext\x19", "text");
    let first_id = first.id;
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::DispatchFailed(PiAction::Deliver(first)),
    });
    let second = expect_send(&mut w, "\n\x19", "text");
    assert_ne!(first_id, second.id);
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Delivered {
            id: second.id,
            result: Err("no model".into()),
        },
    });
    assert!(
        keys(&mut w, ":pimodel\n").is_none(),
        "rejection is not an idle signal"
    );
    keys(&mut w, ":piprompt\n");
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    expect_send(&mut w, "\x19", "text");
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ended(Some("Pi disconnected".into())),
    });
    assert!(keys(&mut w, "\n\x19").is_none());
    assert_eq!(w.document.snapshot().to_string(), "text");
    keys(&mut w, "\x1b:qa\n");
    assert!(!w.should_quit);
    assert!(w.message.contains("Unsent Pi draft"));
}
