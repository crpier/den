//! The wire representation contains prose and image blocks, not Den attachment labels.
use std::{io::Cursor, sync::Arc};

use crate::document::ImageReference;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::{MAX_DRAFT_BYTES, MAX_RECORD, PiModel};

#[cfg(test)]
mod tests;

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiDeliveryKind {
    Prompt,
    FollowUp,
    Steer,
}

pub struct PiDelivery {
    pub id: u64,
    pub kind: PiDeliveryKind,
    pub message: PiMessage,
}

pub struct PiMessage {
    text: String,
    images: Vec<PiImage>,
}

struct PiImage {
    mime: &'static str,
    bytes: Arc<[u8]>,
}

impl PiMessage {
    pub(crate) fn new(text: String, images: &[&ImageReference]) -> Result<Self, &'static str> {
        if text.len() > MAX_DRAFT_BYTES {
            return Err("Pi message text exceeds the draft limit");
        }
        if images.len() > MAX_IMAGES
            || images.iter().map(|image| image.bytes.len()).sum::<usize>() > MAX_IMAGE_BYTES
        {
            return Err("Pi image payload exceeds 16 attachments or 8 MiB total");
        }
        let images = images
            .iter()
            .map(|image| {
                let reader = image::ImageReader::new(Cursor::new(image.bytes.as_ref()))
                    .with_guessed_format()
                    .map_err(|_| "Cannot read Pi image format")?;
                let mime = match reader.format() {
                    Some(image::ImageFormat::Png) => "image/png",
                    Some(image::ImageFormat::Jpeg) => "image/jpeg",
                    Some(image::ImageFormat::Gif) => "image/gif",
                    _ => return Err("Pi image must be PNG, JPEG or GIF"),
                };
                if mime != image.mime_type.as_ref() {
                    return Err("Pi image MIME type does not match the payload");
                }
                let (width, height) = reader
                    .into_dimensions()
                    .map_err(|_| "Pi image has an invalid header")?;
                if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 40_000_000 {
                    return Err("Pi image dimensions are invalid or exceed 40 megapixels");
                }
                Ok(PiImage {
                    mime,
                    bytes: Arc::clone(&image.bytes),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { text, images })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    pub(crate) fn validate_model(&self, model: Option<&PiModel>) -> Result<(), &'static str> {
        if self.has_images() && !model.is_some_and(|model| model.accepts_images()) {
            return Err("The active Pi model does not advertise image input");
        }
        Ok(())
    }

    pub(super) fn wire(&self, operation: &str, id: &str) -> Value {
        let mut command = json!({"type": operation, "id": id, "message": self.text});
        if self.has_images() {
            command["images"] = Value::Array(self.images.iter().map(|image| json!({
                "type": "image", "mimeType": image.mime, "data": STANDARD.encode(&image.bytes),
            })).collect());
        }
        command
    }
}

// A ceiling on raw image data protects both the outgoing command and the echoed
// message event, which adds text, base64 expansion, and protocol metadata.
const _: () = assert!(MAX_IMAGE_BYTES.div_ceil(3) * 4 + MAX_DRAFT_BYTES * 6 + 4096 < MAX_RECORD);

pub(super) fn remote_queue(value: &Value) -> Option<(Vec<String>, Vec<String>)> {
    fn texts(value: &Value) -> Option<Vec<String>> {
        let values = value.as_array()?;
        Some(
            values
                .iter()
                .take(256)
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        )
    }
    Some((texts(&value["steering"])?, texts(&value["followUp"])?))
}

pub(super) struct ProbeState {
    pub(super) streaming: bool,
    pub(super) compacting: bool,
    pub(super) pending_messages: Option<u64>,
}

impl ProbeState {
    pub(super) fn parse(value: &Value) -> Self {
        Self {
            streaming: value["isStreaming"] == true,
            compacting: value["isCompacting"] == true,
            pending_messages: value["pendingMessageCount"].as_u64(),
        }
    }
}

pub(super) fn verified_idle(value: &Value) -> bool {
    value["isStreaming"] == false
        && value["isCompacting"] == false
        && value["pendingMessageCount"].as_u64() == Some(0)
}

#[derive(Clone, Copy, Default)]
pub(super) struct ContextAfterCompaction {
    pub(super) estimated: Option<u64>,
    pub(super) model_window: Option<u64>,
    pub(super) compacted_last: bool,
    pub(super) awaiting_usage: bool,
    pub(super) automatic: u64,
}

impl ContextAfterCompaction {
    pub(super) fn compacted_since(&self, sequence: u64) -> bool {
        self.compacted_last && self.automatic > sequence
    }

    pub(super) fn observe(&mut self, message: &Value) -> bool {
        match message["type"].as_str() {
            Some("compaction_end")
                if message["result"].is_object() && message["aborted"] != true =>
            {
                self.estimated = message["result"]["estimatedTokensAfter"].as_u64();
                let automatic =
                    matches!(message["reason"].as_str(), Some("threshold" | "overflow"));
                self.compacted_last = automatic && message["willRetry"] != true;
                self.automatic += u64::from(automatic);
                self.awaiting_usage = true;
                return true;
            }
            Some("compaction_start" | "agent_start" | "message_start") => {
                self.compacted_last = false
            }
            _ => {}
        }
        false
    }
}
