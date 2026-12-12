//! Search what the current Pi projection can display; never load another session.
use std::sync::Arc;

use super::{Candidate, Picker, Source, Target};
use crate::{
    document::{
        Document,
        rendered_markdown::{PiBlock, PiEntryKind},
    },
    workspace::lookups::Origin,
};

pub(in crate::workspace) struct Passage {
    pub(in crate::workspace) origin: Origin,
    pub(in crate::workspace) offset: usize,
    pub(super) reply: bool,
    pub(super) text: Arc<str>,
    counterpart: Option<Arc<str>>,
}

impl Passage {
    pub(super) fn preview(&self) -> String {
        let companion = self.counterpart.as_deref();
        let (prompt, reply) = if self.reply {
            (
                companion.unwrap_or("(No prompt on this page.)"),
                &*self.text,
            )
        } else {
            (
                &*self.text,
                companion.unwrap_or("(No reply in this view yet.)"),
            )
        };
        let mut output = String::new();
        for (role, body) in [("You", prompt), ("Pi", reply)] {
            output.push_str(role);
            output.push('\n');
            // Keep each side of the exchange in view rather than spending the
            // whole preview showing the beginning of a long prompt or tool log.
            let excerpt = clipped(body, 540)
                .lines()
                .take(3)
                .collect::<Vec<_>>()
                .join("\n");
            let visible = if excerpt.is_empty() {
                "(No visible text.)"
            } else {
                &excerpt
            };
            output.push_str(visible);
            if excerpt.len() < body.len() {
                output.push('…');
            }
            output.push_str("\n\n");
        }
        output
    }
}

fn clipped(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Picker {
    pub(in crate::workspace) fn pi_conversation(
        origin: Origin,
        document: &Document,
    ) -> Option<Self> {
        let reader = document.rendered_markdown()?;
        let blocks = &reader.pi_blocks;
        let mut passages: Vec<Passage> = Vec::new();
        let mut prompt = None::<usize>;
        for entry in &reader.pi_entries {
            let reply = match entry.kind {
                PiEntryKind::Assistant => true,
                PiEntryKind::User => false,
                _ => continue,
            };
            let mut text = String::new();
            let first = blocks.partition_point(|&(start, _)| start < entry.offset);
            for (index, &(offset, block)) in blocks.iter().enumerate().skip(first) {
                let start = match block {
                    PiBlock::Message(key) if key == entry.key => {
                        document.line_start(document.line_of(offset) + 1)
                    }
                    PiBlock::Body(key, _) if key == entry.key => offset,
                    PiBlock::Thinking(_) => continue,
                    _ => break,
                };
                let end = blocks
                    .get(index + 1)
                    .map_or(document.len(), |&(start, _)| start);
                if start < end {
                    let section = document.slice(start..end);
                    if !text.is_empty() && !section.trim().is_empty() {
                        text.push('\n');
                    }
                    text.push_str(section.trim());
                }
            }
            let text: Arc<str> = text.into();
            let counterpart = if reply {
                prompt.map(|index| {
                    let prompt = &mut passages[index];
                    if !text.is_empty() {
                        prompt.counterpart = Some(Arc::clone(&text));
                    }
                    Arc::clone(&prompt.text)
                })
            } else {
                prompt = Some(passages.len());
                None
            };
            passages.push(Passage {
                origin,
                offset: entry.offset,
                reply,
                text,
                counterpart,
            });
        }
        if passages.is_empty() {
            return None;
        }
        // Newest first for browsing without a query; filtering uses the shared matcher.
        let rows: Vec<_> = passages
            .into_iter()
            .rev()
            .map(|passage| {
                let mut label = String::new();
                for word in passage.text.split_whitespace() {
                    if !label.is_empty() {
                        label.push(' ');
                    }
                    label.push_str(word);
                    if label.len() > 200 {
                        label.truncate(clipped(&label, 200).len());
                        label.push('…');
                        break;
                    }
                }
                if label.is_empty() {
                    label.push_str("(No visible text)");
                }
                Candidate {
                    label,
                    target: Target::PiExchange(passage),
                }
            })
            .collect();
        let prompts = rows
            .iter()
            .enumerate()
            .filter_map(|(index, candidate)| match &candidate.target {
                Target::PiExchange(passage) if !passage.reply => Some(index),
                _ => None,
            })
            .collect();
        let mut picker = Self::with_candidates(Source::PiConversation, rows.into());
        picker.matches = prompts;
        Some(picker)
    }

    pub(super) fn exchange_visible(&self, candidate: &Candidate) -> bool {
        !matches!(&candidate.target, Target::PiExchange(passage) if passage.reply && !self.pi_replies)
    }
}
