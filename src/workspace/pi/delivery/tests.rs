use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};

use super::*;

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
