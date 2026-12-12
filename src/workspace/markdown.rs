//! Native Markdown navigation and rendered-media clipboard operations.

use crate::{
    document::rendered_markdown::MediaKind,
    editing::{Operator, selection::SelectionKind},
};

use super::{ClipboardRequest, Effect, Workspace, picker::Picker};

impl Workspace {
    pub(super) fn jump_to_heading(&mut self, backward: bool, count: usize, level: Option<u8>) {
        let headings = match self.document.markdown_headings() {
            Ok(Some(headings)) => headings,
            Ok(None) => return,
            Err(error) => {
                self.message = error.into();
                return;
            }
        };
        let matches_level = |heading: &&crate::document::rendered_markdown::MarkdownHeading| {
            level.is_none_or(|level| heading.level == level)
        };
        let cursor = self.view.cursor;
        let index = count.saturating_sub(1);
        let target = if backward {
            let end = headings.partition_point(|heading| heading.range.end <= cursor);
            headings[..end]
                .iter()
                .rev()
                .filter(matches_level)
                .nth(index)
        } else {
            let start = headings.partition_point(|heading| heading.range.start <= cursor);
            headings[start..].iter().filter(matches_level).nth(index)
        }
        .map(|heading| heading.range.start);
        if let Some(offset) = target {
            self.land_on_heading(offset);
        } else {
            let direction = if backward { "previous" } else { "next" };
            self.message = match level {
                Some(level) => format!("No {direction} H{level} heading"),
                None => format!("No {direction} heading"),
            };
        }
    }

    pub(super) fn pick_markdown_headings(&mut self) {
        let origin = self.lookup_origin();
        match self.document.markdown_headings() {
            Ok(Some([])) => self.message = "No Markdown headings".into(),
            Ok(Some(headings)) => {
                self.picker = Some(Picker::markdown_headings(origin, headings));
                self.message.clear();
            }
            Ok(None) => {}
            Err(error) => self.message = error.into(),
        }
    }

    pub(super) fn land_on_heading(&mut self, offset: usize) {
        let origin = self.current_location();
        self.land_at(offset);
        self.record_jump(origin);
    }

    pub(super) fn jump_to_media(&mut self, backward: bool, count: usize, video: bool) {
        if !video && self.document.accepts_rich_text() {
            self.jump_to_rich_image(backward, count);
            return;
        }
        let Some(rendered) = self.document.rendered_markdown() else {
            return;
        };
        let images = &rendered.images;
        let matches_kind = |image: &&crate::document::rendered_markdown::MarkdownImage| {
            (image.kind == MediaKind::Video) == video
        };
        let index = count.saturating_sub(1);
        let target = if backward {
            let end = images.partition_point(|image| image.range.end <= self.view.cursor);
            images[..end].iter().rev().filter(matches_kind).nth(index)
        } else {
            let start = images.partition_point(|image| image.range.start <= self.view.cursor);
            images[start..].iter().filter(matches_kind).nth(index)
        };
        let Some(image) = target else {
            let direction = if backward { "previous" } else { "next" };
            let kind = if video { "video" } else { "image" };
            self.message = format!("No {direction} {kind}");
            return;
        };
        let offset = image.range.start;
        let reveal = image.standalone && image.picture.is_some();
        let origin = self.current_location();
        self.land_at(offset);
        if reveal {
            self.prepare_active_viewport();
        }
        if reveal
            && let Some(viewport) = &self.view.viewport
            && viewport.picture_rows() > 0
            && let Some(layout) = &viewport.wrapped
            && layout.caret_row + usize::from(viewport.picture_rows()) >= layout.rows.len()
        {
            // Put the marker near the top. Normal cursor context still applies
            // and the picture has enough room below it to be placed.
            self.view.top_line = self.document.line_of(offset);
            self.view.wrap_top = None;
            self.prepare_active_viewport();
        }
        self.record_jump(origin);
    }

    // The outer Option means this was a media selection, even if producing
    // a clipboard effect failed. Plain text yanks keep the regular registers.
    pub(super) fn yank_markdown_image(&mut self, operator: Operator) -> Option<Option<Effect>> {
        if !matches!(operator, Operator::Yank | Operator::ClipboardYank) {
            return None;
        }
        let selection = self.view.selection?;
        let rendered = self.document.rendered_markdown()?;
        if selection.kind == SelectionKind::Blockwise {
            return None;
        }
        let range = selection.range(&self.document, self.view.cursor);
        let images = &rendered.images[rendered
            .images
            .partition_point(|image| image.range.end <= range.start)..];
        let images = images
            .iter()
            .take_while(|image| image.range.start < range.end)
            .filter(|image| image.kind == MediaKind::Image);
        let mut text = String::new();
        let mut start = range.start;
        let mut count = 0;
        let mut picture = None;
        for image in images {
            count += 1;
            if start < image.range.start {
                text.push_str(&self.document.slice(start..image.range.start));
            }
            start = image.range.end.min(range.end);
            // Remove exactly the image's line ending. A second newline
            // belongs to the next selected (empty) text row.
            if image.standalone
                && start < range.end
                && self.document.snapshot().byte(start) == b'\n'
            {
                start += 1;
            }
            if count == 1 {
                picture = image
                    .picture
                    .as_ref()
                    .map(|picture| picture.clipboard_png());
            }
        }
        if count == 0 {
            return None;
        }
        if start < range.end {
            text.push_str(&self.document.slice(start..range.end));
        }
        self.take_selection();
        if self.replaying_macro() {
            self.message = "Image clipboard copies are not available in macros".into();
            return Some(None);
        }
        if !text.is_empty() {
            let effect = self.copy_to_clipboard(text);
            if effect.is_some() {
                self.message = "Copied text only; images skipped".into();
            }
            return Some(effect);
        }
        if count != 1 {
            self.message = "Select one image to copy it".into();
            return Some(None);
        }
        let png = match picture {
            Some(Ok(png)) => png,
            Some(Err(message)) => {
                self.message = message.into();
                return Some(None);
            }
            None => {
                self.message = "Image is unavailable to copy".into();
                return Some(None);
            }
        };
        if self.clipboard_request.is_some() {
            self.message = "Clipboard request already in progress".into();
            return Some(None);
        }
        self.clipboard_request = Some(ClipboardRequest::Copy);
        Some(Some(Effect::ImageClipboard(png)))
    }
}
