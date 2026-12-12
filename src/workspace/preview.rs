//! Read-only previews share focus and cursor behavior, not their content or layout.
use super::{
    DiffHunk, Workspace,
    git::{BlameTable, FullBlame},
    lookups::Origin,
};
use crate::editing::{Input, Mode};
use std::{ops::Range, sync::Arc};

pub(crate) enum PreviewContent {
    Diagnostics,
    Git {
        title: String,
        lines: Vec<GitPreviewLine>,
    },
    ComparisonHunk {
        index: usize,
        total: usize,
        hunk: Arc<DiffHunk>,
    },
    Symbol(String),
    LinkDestination(String),
    Blame(String),
    FullBlame(FullBlame),
    BlameFile(BlameTable),
}

pub(crate) struct GitPreviewLine {
    pub text: String,
    pub inline: Option<Range<usize>>,
    pub inserted: bool,
}

pub(crate) struct Preview {
    pub content: PreviewContent,
    origin: Origin,
    prefix: usize,
    comparison_viewport: Option<ComparisonViewport>,
    pub(crate) comparison: Option<Box<super::PatchText>>,
    pub cursor: PreviewCursor,
}

struct ComparisonViewport {
    top_line: usize,
    left_column: usize,
    wrap_top: Option<super::wrap::Start>,
}

#[derive(Default)]
pub(crate) struct PreviewCursor {
    pub focused: bool,
    row: usize,
    column: usize,
    top: usize,
    pub(crate) left: usize,
}

impl PreviewCursor {
    /// Clamp the read-only caret after wrapping or a resize. The body caret
    /// does not move when this independent viewport scrolls.
    pub(crate) fn layout(&mut self, rows: usize, height: usize) -> (usize, Option<(usize, usize)>) {
        if rows == 0 || height == 0 {
            return (0, None);
        }
        self.row = self.row.min(rows - 1);
        self.top = self.top.min(rows.saturating_sub(height));
        if self.row < self.top {
            self.top = self.row;
        }
        if self.row >= self.top + height {
            self.top = self.row + 1 - height;
        }
        (
            self.top,
            self.focused.then_some((self.row - self.top, self.column)),
        )
    }

    fn move_cursor(&mut self, input: Input) {
        match input {
            Input::Up | Input::Char('k') => self.row = self.row.saturating_sub(1),
            Input::Down | Input::Char('j') => self.row = self.row.saturating_add(1),
            Input::Control('u') => self.row = self.row.saturating_sub(8),
            Input::Control('d') => self.row = self.row.saturating_add(8),
            Input::Left | Input::Char('h') => self.column = self.column.saturating_sub(1),
            Input::Right | Input::Char('l') => self.column = self.column.saturating_add(1),
            Input::Home | Input::Char('0') => self.column = 0,
            Input::End | Input::Char('$') => self.column = usize::MAX,
            _ => {}
        }
    }

    pub(crate) fn row(&self) -> usize {
        self.row
    }

    pub(crate) fn clamp_column(&mut self, column: usize) {
        self.column = column;
    }
}

impl PreviewContent {
    fn binding(&self) -> &'static [char] {
        match self {
            Self::Diagnostics => &['g', ';'],
            Self::Git { .. } | Self::ComparisonHunk { .. } => &['g', '/'],
            Self::Symbol(_) | Self::LinkDestination(_) => &['K'],
            Self::Blame(_) => &['g', 'l'],
            Self::FullBlame(_) => &['g', 'L'],
            Self::BlameFile(_) => &[],
        }
    }
}

impl Workspace {
    pub(super) fn show_preview(&mut self, content: PreviewContent) {
        self.preview = Some(Preview {
            content,
            origin: self.lookup_origin(),
            prefix: 0,
            comparison_viewport: None,
            comparison: None,
            cursor: PreviewCursor::default(),
        });
    }

    pub(super) fn focus_preview_row(&mut self, row: usize) {
        if let Some(preview) = &mut self.preview {
            preview.cursor.focused = true;
            preview.cursor.row = row;
        }
    }

    pub(crate) fn preview(&self) -> Option<&Preview> {
        let preview = self.preview.as_ref()?;
        let current = self.lookup_origin();
        let captured = preview.comparison.is_some() && preview.origin.same_view(current);
        ((preview.origin == current || captured)
            && self.modal.mode() == Mode::Normal
            && (!matches!(preview.content, PreviewContent::Diagnostics)
                || self.diagnostics_on_cursor_line().next().is_some()))
        .then_some(preview)
    }

    pub(crate) fn preview_origin_changed(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|preview| preview.origin != self.lookup_origin())
    }

    pub(super) fn comparison_hunk_focused(&self) -> bool {
        self.preview()
            .is_some_and(|preview| preview.comparison.is_some())
    }

    pub(super) fn dismiss_comparison_hunk(&mut self) {
        if let Some(preview) = self.preview.take()
            && let Some(viewport) = preview.comparison_viewport
            && preview.origin == self.lookup_origin()
        {
            self.view.top_line = viewport.top_line;
            self.view.left_column = viewport.left_column;
            self.view.wrap_top = viewport.wrap_top;
            self.prepare_active_viewport();
        }
    }

    pub(super) fn remember_comparison_viewport(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.comparison_viewport = Some(ComparisonViewport {
                top_line: self.view.top_line,
                left_column: self.view.left_column,
                wrap_top: self.view.wrap_top,
            });
        }
    }

    pub(super) fn preview_input(&mut self, input: Input) -> Option<Input> {
        if self.preview().is_none() {
            // A pending first key still belongs to the editor if an async
            // publication has made the preview obsolete in the meantime.
            if let Some(preview) = self.preview.take() {
                self.release_preview_prefix(&preview);
            }
            return Some(input);
        }
        let preview = self.preview.as_mut().unwrap();
        if matches!(input, Input::Escape | Input::Control('c'))
            || (preview.cursor.focused && input == Input::Char('q'))
        {
            self.preview = None;
            return None;
        }
        if preview.cursor.focused {
            if matches!(preview.content, PreviewContent::BlameFile(_)) {
                let pending_g = std::mem::take(&mut preview.prefix) == 1;
                match input {
                    Input::Char('g') if pending_g => preview.cursor.row = 0,
                    Input::Char('g') => preview.prefix = 1,
                    Input::Char('G') => preview.cursor.row = usize::MAX,
                    _ => preview.cursor.move_cursor(input),
                }
            } else {
                preview.cursor.move_cursor(input);
            }
            return None;
        }
        let binding = preview.content.binding();
        if binding
            .get(preview.prefix)
            .is_some_and(|&key| input == Input::Char(key))
        {
            preview.prefix += 1;
            preview.cursor.focused = preview.prefix == binding.len();
            if preview.cursor.focused {
                preview.prefix = 0;
                if matches!(preview.content, PreviewContent::ComparisonHunk { .. }) {
                    self.focus_comparison_hunk(0);
                }
            }
            return None;
        }
        let preview = self.preview.take().unwrap();
        self.release_preview_prefix(&preview);
        Some(input)
    }

    fn release_preview_prefix(&mut self, preview: &Preview) {
        // A proper prefix arms the Normal parser without executing a command.
        // Let the following nonmatching key finish that command.
        if preview.cursor.focused {
            return;
        }
        for &key in &preview.content.binding()[..preview.prefix] {
            let _ = self.handle(Input::Char(key));
        }
    }
}
