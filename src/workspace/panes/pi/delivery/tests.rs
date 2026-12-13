use std::sync::Arc;

use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
use serde_json::json;

use super::*;
use crate::{
    document::{ImageReference, RichText},
    editing::{Input, Mode},
    workspace::pi::{PiAction, PiEvent, PiModel, PiUpdate},
};

fn picture() -> RichText {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(&[238, 2, 4], 1, 1, ExtendedColorType::Rgb8)
        .unwrap();
    RichText::image(ImageReference {
        label: Arc::from("[screenshot]"),
        bytes: bytes.into(),
        mime_type: Arc::from("image/png"),
        filename: None,
        pixel_size: Some((1, 1)),
    })
    .unwrap()
}

fn draft() -> Workspace {
    let mut w = Workspace::new(Document::from_pi_draft(""));
    w.pi.draft = Some(w.active_document_id());
    w.pi.state = State::Running;
    w
}

fn image_model() -> PiModel {
    PiModel::parse(&json!({"provider":"fixture", "id":"visual", "input":["text", "image"]}))
        .unwrap()
}

fn type_text(w: &mut Workspace, text: &str) {
    for key in text.chars() {
        assert!(
            matches!(
                w.handle(Input::Char(key)),
                None | Some(Effect::PathCompletion(_))
            ),
            "unexpected effect from {key:?}"
        );
    }
}

#[test]
fn counted_insert_sends_and_acknowledges_the_expanded_draft_once() {
    let mut w = draft();
    w.pi.state = State::Idle;
    type_text(&mut w, "3iABC");
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = w.handle(Input::Control('y')) else {
        panic!("expected a prompt");
    };
    assert_eq!(submission.kind, PiDeliveryKind::Prompt);
    assert_eq!(submission.message.text(), "ABCABCABC");
    assert!(w.handle(Input::Control('y')).is_none());
    assert!(w.message.contains("nothing was resent"));
    assert!(w.pi_queue_rows().next().is_none());
    assert!(
        w.finish_pi(PiUpdate {
            generation: 0,
            event: PiEvent::Delivered {
                id: submission.id,
                result: Ok(())
            }
        })
        .is_none()
    );
    assert!(
        w.document.is_empty(),
        "the accepted revision must be cleared"
    );
}

#[test]
fn counted_insert_queues_final_text_and_steers_with_the_final_snapshot() {
    let mut w = draft();
    type_text(&mut w, "3iABC");
    assert!(w.handle(Input::Control('y')).is_none());
    assert_eq!(w.pi_queue_rows().next().unwrap().value.text(), "ABCABCABC");
    assert!(w.document.is_empty());

    type_text(&mut w, "2iXY");
    let Some(Effect::Pi(PiRequest::Deliver(request))) = w.handle(Input::Control('g')) else {
        panic!("expected a steer");
    };
    assert!(request.kind == PiDeliveryKind::Steer);
    type_text(&mut w, "a!");
    w.finish_pi(PiUpdate {
        generation: 0,
        event: PiEvent::Delivered {
            id: request.id,
            result: Err("test rejection".into()),
        },
    });
    assert_eq!(w.document.snapshot().to_string(), "XYXY!");
    assert_eq!(w.retract_pi_queue_row(request.id).unwrap().text(), "XYXY");
}

#[test]
fn counted_insert_finishes_before_routing_draft_commands() {
    let mut w = draft();
    type_text(&mut w, "i/compact ");
    w.handle(Input::Escape);
    type_text(&mut w, "3aABC");
    assert!(w.handle(Input::Control('y')).is_none());
    let row = w.pi_queue_rows().next().unwrap();
    assert!(row.kind == PiQueueKind::Compact);
    assert_eq!(row.value.text(), "ABCABCABC");

    let mut w = draft();
    w.pi.state = State::Idle;
    type_text(&mut w, "i/nam");
    w.handle(Input::Escape);
    type_text(&mut w, "2ae");
    assert!(
        matches!(w.handle(Input::Control('y')), Some(Effect::Pi(PiRequest::Deliver(submission))) if submission.message.text() == "/namee")
    );
}

#[test]
fn counted_insert_refuses_delivery_when_expanding_would_overflow_the_draft() {
    use crate::workspace::pi::MAX_DRAFT_BYTES;

    // The first case fails before replay; the second runs into the total
    // draft limit during replay, after some of the expansion was inserted.
    for bytes in [MAX_DRAFT_BYTES / 2 + 1, MAX_DRAFT_BYTES / 2] {
        let mut w = draft();
        type_text(&mut w, "3i");
        assert!(w.handle(Input::Paste("x".repeat(bytes))).is_none());
        assert!(w.handle(Input::Control('y')).is_none());
        assert!(w.pi_queue_rows().next().is_none());
        assert!(!w.pi.delivery.has_in_flight());
        let retained = if bytes * 2 > MAX_DRAFT_BYTES {
            bytes
        } else {
            bytes * 2
        };
        assert_eq!(w.document.snapshot().to_string(), "x".repeat(retained));
        assert!(
            w.message.contains("limit") && w.message.ends_with("; draft kept"),
            "{}",
            w.message
        );
    }
}

#[test]
fn empty_ordinary_insert_submit_leaves_the_draft_ready_for_typing() {
    let mut w = draft();
    w.pi.state = State::Idle;
    type_text(&mut w, "i ");
    let revision = w.document.revision();
    assert!(w.handle(Input::Control('y')).is_none());
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert_eq!(w.document.revision(), revision);
    type_text(&mut w, "text");
    assert!(
        matches!(w.handle(Input::Control('y')), Some(Effect::Pi(PiRequest::Deliver(submission))) if submission.message.text() == " text")
    );
}

#[test]
fn queue_retraction_preserves_images_and_does_not_edit_the_draft() {
    let mut w = draft();
    w.pi.model = Some(image_model());
    w.document.replace_rich(0..0, picture(), 0, 0).unwrap();
    let snapshot = draft_snapshot(&w.document);
    assert!(w.handle(Input::Control('y')).is_none());
    let row = w.pi_queue_rows().next().unwrap();
    assert_eq!(row.label(), "Follow up");
    assert!(row.retractable());
    let id = row.id;
    assert!(w.document.rich_spans().is_empty());
    w.document
        .replace_rich(0..0, RichText::plain("new draft"), 0, 0)
        .unwrap();
    assert_eq!(w.retract_pi_queue_row(id), Ok(snapshot));
    assert_eq!(w.document.rich_content().text(), "new draft");
    assert!(w.retract_pi_queue_row(id).is_err());
    assert!(
        w.finish_pi(PiUpdate {
            generation: 0,
            event: PiEvent::Ready
        })
        .is_none()
    );
}

#[test]
fn rejected_inflight_rich_follow_up_moves_to_recovery_without_retry() {
    let mut w = draft();
    w.pi.model = Some(image_model());
    w.document.replace_rich(0..0, picture(), 0, 0).unwrap();
    let snapshot = draft_snapshot(&w.document);
    assert!(w.send_pi_prompt(false).is_none());
    let id = w.pi_queue_rows().next().unwrap().id;
    let Some(PiRequest::Deliver(request)) = w.finish_pi(PiUpdate {
        generation: 0,
        event: PiEvent::Ready,
    }) else {
        panic!("expected a queued follow-up");
    };
    assert_eq!(request.id, id);
    assert!(request.message.has_images());
    assert!(w.retract_pi_queue_row(id).is_err());
    w.finish_pi(PiUpdate {
        generation: 0,
        event: PiEvent::Delivered {
            id,
            result: Err("test failure".into()),
        },
    });
    assert!(
        w.finish_pi(PiUpdate {
            generation: 0,
            event: PiEvent::Ready
        })
        .is_none()
    );
    let row = w.pi_queue_rows().next().unwrap();
    assert_eq!(row.label(), "Recover · not queued");
    assert_eq!(w.retract_pi_queue_row(id), Ok(snapshot));
}

#[test]
fn late_steer_reply_cannot_clear_a_newer_rich_draft_and_disconnect_recovers_the_original() {
    let mut w = draft();
    w.pi.model = Some(image_model());
    w.document.replace_rich(0..0, picture(), 0, 0).unwrap();
    let original = draft_snapshot(&w.document);
    let Some(Effect::Pi(PiRequest::Deliver(request))) = w.send_pi_prompt(true) else {
        panic!("expected a steer");
    };
    w.document
        .replace_rich(0..0, RichText::plain("newer "), 0, 0)
        .unwrap();
    let newer = draft_snapshot(&w.document);
    w.finish_pi(PiUpdate {
        generation: 0,
        event: PiEvent::Ended(Some("uncertain".into())),
    });
    w.finish_pi(PiUpdate {
        generation: 0,
        event: PiEvent::Delivered {
            id: request.id,
            result: Ok(()),
        },
    });
    assert_eq!(draft_snapshot(&w.document), newer);
    assert_eq!(w.retract_pi_queue_row(request.id), Ok(original));
}

#[test]
fn unknown_or_text_only_model_refuses_image_submission_without_editing() {
    let mut w = draft();
    w.pi.state = State::Idle;
    w.document.replace_rich(0..0, picture(), 0, 0).unwrap();
    let snapshot = draft_snapshot(&w.document);
    type_text(&mut w, "a");
    assert!(w.handle(Input::Control('y')).is_none());
    assert!(w.message.contains("does not advertise image input"));
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert_eq!(draft_snapshot(&w.document), snapshot);
    w.pi.model = PiModel::parse(&json!({"provider":"fixture", "id":"text", "input":["text"]}));
    assert!(w.handle(Input::Control('y')).is_none());
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert_eq!(draft_snapshot(&w.document), snapshot);
}

fn update(w: &mut Workspace, event: PiEvent) -> Option<PiRequest> {
    w.finish_pi(PiUpdate {
        generation: 0,
        event,
    })
}

fn start_prompt(w: &mut Workspace, image: bool) -> (PiDelivery, RegisterValue) {
    w.pi.state = State::Idle;
    w.pi.model = Some(image_model());
    type_text(w, "iprompt");
    w.handle(Input::Escape);
    if image {
        w.document.replace_rich(0..0, picture(), 0, 0).unwrap();
    }
    let original = draft_snapshot(&w.document);
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = w.send_pi_prompt(false) else {
        panic!("expected a prompt");
    };
    assert_eq!(submission.kind, PiDeliveryKind::Prompt);
    assert_eq!(submission.message.text(), "prompt");
    assert_eq!(submission.message.has_images(), image);
    (submission, original)
}

#[test]
fn text_and_image_prompts_gate_follow_ups_until_their_matching_ack_and_ready() {
    for image in [false, true] {
        let mut w = draft();
        let (submission, _) = start_prompt(&mut w, image);
        assert!(w.send_pi_prompt(false).is_none());
        assert!(w.message.contains("nothing was resent"));
        type_text(&mut w, "ccfollow-up");
        assert!(w.send_pi_prompt(false).is_none());
        let queued = w.pi_queue_rows().next().unwrap().id;
        assert_ne!(queued, submission.id);
        type_text(&mut w, "inew unsent draft");
        w.handle(Input::Escape);
        let newer = draft_snapshot(&w.document);
        assert!(update(&mut w, PiEvent::Ready).is_none());
        assert!(
            update(
                &mut w,
                PiEvent::Delivered {
                    id: queued,
                    result: Ok(())
                }
            )
            .is_none()
        );
        assert!(update(&mut w, PiEvent::Ready).is_none());
        assert!(
            update(
                &mut w,
                PiEvent::Delivered {
                    id: submission.id,
                    result: Ok(())
                }
            )
            .is_none()
        );
        assert_eq!(draft_snapshot(&w.document), newer);
        let Some(PiRequest::Deliver(next)) = update(&mut w, PiEvent::Ready) else {
            panic!("expected follow-up dispatch after acknowledgement and readiness");
        };
        assert_eq!(next.kind, PiDeliveryKind::FollowUp);
        assert_eq!(next.id, queued);
        assert_eq!(next.message.text(), "follow-up");
    }
}

#[test]
fn text_and_image_refusals_and_disconnects_keep_the_exact_snapshot_once() {
    enum Failure {
        BeforeDispatch,
        Refused,
        Disconnected,
    }
    for image in [false, true] {
        for edited in [false, true] {
            for failure in [
                Failure::BeforeDispatch,
                Failure::Refused,
                Failure::Disconnected,
            ] {
                let mut w = draft();
                let (submission, original) = start_prompt(&mut w, image);
                let id = submission.id;
                if edited {
                    type_text(&mut w, "A changed");
                    w.handle(Input::Escape);
                }
                let retained = draft_snapshot(&w.document);
                let event = match failure {
                    Failure::BeforeDispatch => {
                        PiEvent::DispatchFailed(PiAction::Deliver(submission))
                    }
                    Failure::Refused => PiEvent::Delivered {
                        id,
                        result: Err("preflight refused".into()),
                    },
                    Failure::Disconnected => PiEvent::Ended(Some("disconnected".into())),
                };
                assert!(update(&mut w, event).is_none());
                assert!(update(&mut w, PiEvent::Delivered { id, result: Ok(()) }).is_none());
                assert!(update(&mut w, PiEvent::Ready).is_none());
                assert_eq!(draft_snapshot(&w.document), retained);
                if edited {
                    assert_eq!(w.retract_pi_queue_row(id), Ok(original));
                } else {
                    assert_eq!(retained, original);
                }
                assert!(w.pi_queue_rows().next().is_none());
            }
        }
    }
}

#[test]
fn remote_duplicates_keep_the_surviving_suffix_identity_and_cannot_be_retracted() {
    let mut delivery = Delivery::default();
    delivery.remote(vec!["repeat".into(), "repeat".into()], Vec::new());
    let retained = delivery.rows().last().unwrap().id;
    delivery.remote(vec!["repeat".into()], Vec::new());
    let row = delivery.rows().next().unwrap();
    assert_eq!(row.id, retained);
    assert_eq!(row.label(), "Steer · Pi");
    assert!(!row.retractable());
    assert!(delivery.retract(retained).is_err());
}
