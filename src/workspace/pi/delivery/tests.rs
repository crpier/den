use std::{process::Stdio, time::Duration};

use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
use tokio::{process::Command, sync::mpsc, time::timeout};

use super::{
    super::{PiAction, PiEvent, delivery_refused, run_child},
    *,
};

fn png(red: u8) -> ImageReference {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(&[red, 2, 4], 1, 1, ExtendedColorType::Rgb8)
        .unwrap();
    ImageReference {
        bytes: bytes.into(),
        mime_type: "image/png".into(),
        label: "[picture]".into(),
        filename: None,
        pixel_size: None,
    }
}

#[test]
fn prompt_and_steer_encode_ordered_image_blocks() {
    let (a, b) = (png(1), png(2));
    let msg = PiMessage::new("Look here".into(), &[&a, &b]).unwrap();
    for kind in ["prompt", "steer"] {
        let wire = msg.wire(kind, "unique");
        assert_eq!(wire["type"], kind);
        assert_eq!(wire["id"], "unique");
        assert_eq!(wire["message"], "Look here");
        for (index, image) in [&a, &b].into_iter().enumerate() {
            let block = &wire["images"][index];
            assert_eq!(block["type"], "image");
            assert_eq!(block["mimeType"], "image/png");
            assert_eq!(
                STANDARD
                    .decode(block["data"].as_str().unwrap())
                    .unwrap()
                    .as_slice(),
                image.bytes.as_ref()
            );
        }
    }
}

#[tokio::test]
async fn prompt_ack_uses_den_identity_and_settlement_cannot_open_the_wire_gate_early() {
    // Drive the real worker with a local fixture, no Pi process or provider.
    let child = Command::new("python3")
        .args([
            "-I",
            "-S",
            "-c",
            r#"
import json, sys

def emit(**record):
    print(json.dumps(record), flush=True)

prompts = 0
preflight = False
for line in sys.stdin:
    request = json.loads(line)
    wire = request['id']
    operation = request['type']
    data = {}
    if operation == 'get_messages':
        data = {'messages': []}
    elif operation == 'get_state':
        preflight = wire.startswith('preflight:')
        data = dict(isStreaming=False, isCompacting=False, pendingMessageCount=0,
                    model=dict(provider='fixture', id='visual', input=['text', 'image']))
    elif operation == 'prompt':
        assert preflight and wire.startswith('prompt:')
        assert request['message'] == 'same prompt'
        assert ('images' in request) == (prompts == 1)
        preflight = False
        prompts += 1
        emit(type='agent_start')
        emit(type='agent_settled')
        data = {'disposition': 'started'}
        emit(type='response', id='prompt:unknown', success=True, data=data)
    else:
        assert operation == 'get_session_stats'
    emit(type='response', id=wire, success=True, data=data)
assert prompts == 2
"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (actions, inbox) = mpsc::channel(8);
    let (updates, mut events) = mpsc::channel(32);
    let worker = tokio::spawn(async move { run_child(child, inbox, &updates, 3).await });
    timeout(Duration::from_secs(3), async {
        while !matches!(events.recv().await.unwrap().event, PiEvent::Ready) {}
        let image = png(1);
        for (id, images) in [(42, [].as_slice()), (43, [&image].as_slice())] {
            actions
                .send(PiAction::Deliver(PiDelivery {
                    id,
                    kind: PiDeliveryKind::Prompt,
                    message: PiMessage::new("same prompt".into(), images).unwrap(),
                }))
                .await
                .unwrap();
            let mut acknowledged = false;
            loop {
                match events.recv().await.unwrap().event {
                    PiEvent::Delivered { id: actual, result } => {
                        assert!(!acknowledged);
                        assert_eq!(actual, id);
                        assert_eq!(result, Ok(()));
                        acknowledged = true;
                    }
                    PiEvent::Ready => {
                        assert!(acknowledged, "settlement does not acknowledge the prompt");
                        break;
                    }
                    _ => {}
                }
            }
        }
        actions.send(PiAction::Shutdown).await.unwrap();
        assert!(worker.await.unwrap().unwrap().is_none());
    })
    .await
    .expect("fake Pi timed out");
}

#[test]
fn preflight_refusal_preserves_id_and_only_defers_still_local_follow_ups() {
    for kind in [
        PiDeliveryKind::Prompt,
        PiDeliveryKind::Steer,
        PiDeliveryKind::FollowUp,
    ] {
        for busy in [false, true] {
            let action = PiAction::Deliver(PiDelivery {
                id: 42,
                kind,
                message: PiMessage::new("refused".into(), &[]).unwrap(),
            });
            let event = delivery_refused(action, "not sent".into(), busy);
            if busy && kind == PiDeliveryKind::FollowUp {
                assert!(matches!(event, PiEvent::FollowUpDeferred(42)));
            } else {
                assert!(
                    matches!(event, PiEvent::Delivered { id: 42, result: Err(reason) } if reason == "not sent")
                );
            }
        }
    }
}

#[test]
fn image_payload_rejects_bad_headers_mismatched_mime_and_oversize() {
    let mut image = png(1);
    image.mime_type = "image/gif".into();
    assert!(
        matches!(PiMessage::new(String::new(), &[&image]), Err(error) if error.contains("MIME"))
    );
    image.mime_type = "image/png".into();
    image.bytes = image.bytes[..8].into();
    assert!(
        matches!(PiMessage::new(String::new(), &[&image]), Err(error) if error.contains("invalid header"))
    );
    image.bytes = vec![0; MAX_IMAGE_BYTES + 1].into();
    assert!(
        matches!(PiMessage::new(String::new(), &[&image]), Err(error) if error.contains("8 MiB"))
    );
}

#[test]
fn required_idle_fields_cannot_be_missing_or_nonzero() {
    let mut state = json!({"isStreaming":false,"isCompacting":false,"pendingMessageCount":0});
    assert!(verified_idle(&state));
    state["pendingMessageCount"] = json!(1);
    assert_eq!(ProbeState::parse(&state).pending_messages, Some(1));
    assert!(!verified_idle(&state));
    state["pendingMessageCount"] = Value::Null;
    assert!(!verified_idle(&state));
}

#[test]
fn successful_automatic_compaction_only_counts_if_no_work_follows() {
    let mut context = ContextAfterCompaction::default();
    let success = json!({"type":"compaction_end","reason":"threshold","result":{"estimatedTokensAfter":4242},"willRetry":false});
    assert!(context.observe(&success));
    assert!(context.compacted_since(0));
    assert!(!context.compacted_since(1));
    assert_eq!(context.estimated, Some(4242));
    context.observe(&json!({"type":"agent_start"}));
    assert!(!context.compacted_since(0));
    assert!(context.awaiting_usage);
    let mut recovery = success;
    recovery["reason"] = json!("overflow");
    recovery["willRetry"] = json!(true);
    assert!(context.observe(&recovery));
    assert!(!context.compacted_since(0));
    assert!(!context.observe(&json!({"type":"compaction_end","aborted":true})));
}
