//! Image attachment requests and navigation share the active draft's edit target.
use std::{io, path::PathBuf};

use crate::{
    document::{ImageReference, RichPart, RichText},
    editing::{Input, Mode},
};

use super::{Effect, InputOwner, Workspace, lookups::Origin};

#[derive(Debug)]
pub enum ImageSource {
    Clipboard,
    File(PathBuf),
}

#[derive(Debug)]
pub struct ImageRequest {
    pub id: u64,
    pub source: ImageSource,
}

#[derive(Default)]
pub(super) struct Images {
    serial: u64,
    pending: Option<Pending>,
    preview: Option<Origin>,
}

struct Pending {
    id: u64,
    origin: Option<(Origin, Option<u64>)>,
}

impl Workspace {
    fn image_origin(&self) -> (Origin, Option<u64>) {
        (
            self.lookup_origin(),
            self.attached_pi_directory()
                .map(|(generation, _)| generation),
        )
    }

    pub(super) fn choose_pi_attachment(&mut self) {
        if self.document.is_pi_draft() {
            self.seed_command_prompt("piattach ");
        } else {
            self.message = "Focus the Pi draft to attach an image".into();
        }
    }

    pub(super) fn attach_pi_image(&mut self, source: ImageSource) -> Option<Effect> {
        if !self.document.is_pi_draft() || self.input_owner() != InputOwner::Editor {
            self.message = "Focus the Pi draft to attach an image".into();
            return None;
        }
        if self.images.pending.is_some() {
            self.message = "Previous image read is still finishing".into();
            return None;
        }
        let source = match source {
            ImageSource::File(path) if path.is_relative() => {
                let Some(directory) = &self.launch_directory else {
                    self.message =
                        "Cannot resolve the attachment path; use an absolute path".into();
                    return None;
                };
                ImageSource::File(directory.join(path))
            }
            source => source,
        };
        self.images.serial = self.images.serial.wrapping_add(1);
        let id = self.images.serial;
        self.images.pending = Some(Pending {
            id,
            origin: Some(self.image_origin()),
        });
        self.message = "Reading image…".into();
        Some(Effect::AttachImage(ImageRequest { id, source }))
    }

    pub(super) fn pi_image_read_pending(&self) -> bool {
        self.images
            .pending
            .as_ref()
            .is_some_and(|pending| pending.origin == Some(self.image_origin()))
    }

    pub(super) fn cancel_image_read(&mut self) {
        if let Some(pending) = &mut self.images.pending {
            pending.origin = None;
        }
    }

    /// Finish the explicit read only if the exact editing context still owns it.
    /// A frontend can retain its decoded preview when this returns true.
    pub fn finish_pi_image(&mut self, id: u64, result: io::Result<ImageReference>) -> bool {
        if self
            .images
            .pending
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return false;
        }
        let origin = self
            .images
            .pending
            .take()
            .and_then(|pending| pending.origin);
        if origin != Some(self.image_origin())
            || self.input_owner() != InputOwner::Editor
            || self.modal.mode() != Mode::Normal
        {
            return false;
        }
        let image = match result {
            Ok(image) => image,
            Err(error) => {
                self.message = format!("Image attachment: {error}");
                return false;
            }
        };
        let content = match RichText::image(image) {
            Ok(content) => content,
            Err(error) => {
                self.message = error.into();
                return false;
            }
        };
        let at = self
            .document
            .rich_span_at(self.view.cursor)
            .filter(|span| matches!(span.part, RichPart::Image(_)))
            .map_or(self.view.cursor, |span| span.range.end);
        if !self.editor().apply_rich_edits(vec![(at..at, content)], at) {
            return false;
        }
        self.view.forget_search_hit();
        self.prepare_active_viewport();
        self.message = "Image attached · K to preview".into();
        true
    }

    pub fn rich_image_at_cursor(&self) -> Option<&ImageReference> {
        let span = self.document.rich_span_at(self.view.cursor)?;
        match &span.part {
            RichPart::Image(image) => Some(image),
            RichPart::Annotation { .. } => None,
        }
    }

    pub(super) fn open_rich_image_preview(&mut self) -> bool {
        if self.rich_image_at_cursor().is_none() {
            return false;
        }
        self.images.preview = Some(self.lookup_origin());
        self.message.clear();
        true
    }

    pub fn pi_image_preview(&self) -> Option<&ImageReference> {
        (self.images.preview == Some(self.lookup_origin()))
            .then(|| self.rich_image_at_cursor())
            .flatten()
    }

    pub(super) fn pi_image_preview_input(&mut self, input: Input) {
        if matches!(
            input,
            Input::Escape | Input::Control('c') | Input::Char('q')
        ) {
            self.images.preview = None;
        }
    }

    pub(super) fn jump_to_rich_image(&mut self, backward: bool, count: usize) {
        let spans = self.document.rich_spans();
        let cursor = self.view.cursor;
        let index = count.saturating_sub(1);
        let is_image = |span: &&crate::document::RichSpan| matches!(span.part, RichPart::Image(_));
        let next = if backward {
            let end = spans.partition_point(|span| span.range.end <= cursor);
            spans[..end].iter().rev().filter(is_image).nth(index)
        } else {
            let start = spans.partition_point(|span| span.range.start <= cursor);
            spans[start..].iter().filter(is_image).nth(index)
        };
        if let Some(span) = next {
            let offset = span.range.start;
            let origin = self.current_location();
            self.land_at(offset);
            self.record_jump(origin);
        } else {
            self.message = if backward {
                "No previous image"
            } else {
                "No next image"
            }
            .into();
        }
    }
}
