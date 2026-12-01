//! Revision-scoped, display-only chunks after a document line.
use std::collections::BTreeMap;

const MAX_ROWS: usize = 8192;
const MAX_CHUNKS: usize = 64;
const MAX_CHUNK_BYTES: usize = 4096;
const MAX_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtualTextStyle {
    Plain,
    Error,
    Warn,
    Info,
    Hint,
}

#[derive(Clone, Debug)]
pub struct VirtualTextChunk {
    pub text: String,
    pub style: VirtualTextStyle,
}

impl VirtualTextChunk {
    pub fn new(text: impl Into<String>, style: VirtualTextStyle) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }
}

#[derive(Default)]
pub(super) struct VirtualText(BTreeMap<usize, Vec<VirtualTextChunk>>);

impl VirtualText {
    pub(super) fn replace(
        &mut self,
        line_count: usize,
        rows: impl IntoIterator<Item = (usize, Vec<VirtualTextChunk>)>,
    ) {
        let mut budget = MAX_TEXT_BYTES;
        self.0.clear();
        for (line, mut chunks) in rows.into_iter().take(MAX_ROWS) {
            if line >= line_count {
                continue;
            }
            chunks.truncate(MAX_CHUNKS);
            chunks.retain_mut(|chunk| {
                if budget == 0 || chunk.text.is_empty() {
                    return false;
                }
                let mut limit = budget.min(MAX_CHUNK_BYTES).min(chunk.text.len());
                while !chunk.text.is_char_boundary(limit) {
                    limit -= 1;
                }
                chunk.text.truncate(limit);
                // Don't retain the producer's original allocation for truncated text.
                chunk.text.shrink_to_fit();
                budget -= limit;
                limit > 0
            });
            if !chunks.is_empty() {
                chunks.shrink_to_fit();
                self.0.insert(line, chunks);
            }
            if budget == 0 {
                break;
            }
        }
    }

    pub(super) fn line(&self, line: usize) -> &[VirtualTextChunk] {
        self.0.get(&line).map_or(&[], Vec::as_slice)
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}
