//! Search what the current Pi projection can display; never load another session.
use std::sync::Arc;

use super::{Candidate, Picker, Source, Target};
use crate::{
    document::{
        Document,
        rendered_markdown::{PiBlock, PiEntryKind, PiTone},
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

pub(super) struct Search {
    pub(super) prompt_count: usize,
    // Candidate indices in query rank order, independent of the visible scope.
    ranked: Vec<usize>,
    // Restore a temporarily hidden selection unless the user moves or edits.
    hidden_reply: Option<usize>,
}

impl Search {
    pub(super) fn clear_query_results(&mut self) {
        self.ranked.clear();
        self.clear_hidden_reply();
    }

    pub(super) fn clear_hidden_reply(&mut self) {
        self.hidden_reply = None;
    }

    fn scoped(&self, candidates: &[Candidate], replies: bool) -> Vec<usize> {
        self.ranked
            .iter()
            .copied()
            .filter(|&index| replies || !is_reply(&candidates[index]))
            .collect()
    }
}

fn is_reply(candidate: &Candidate) -> bool {
    matches!(&candidate.target, Target::PiExchange(passage) if passage.reply)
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
                    // The next block can be beyond an unowned activity line at
                    // the live tail. Only consume lines owned by this message.
                    let (mut body_start, mut body_end) = (start, start);
                    for line in section.split_inclusive('\n') {
                        if reader.pi_block_at(body_end) != Some(block) {
                            break;
                        }
                        // Skip the synthetic truncation notice, not user prose.
                        let leading_notice = body_start == body_end
                            && (line.trim().is_empty()
                                || reader.pi_tone_at(body_end) == PiTone::Muted);
                        body_end += line.len();
                        if leading_notice {
                            body_start = body_end;
                        }
                    }
                    let body = section[body_start - start..body_end - start].trim();
                    if !text.is_empty() && !body.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(body);
                }
            }
            // An assistant round can contain only calls or thinking. Neither
            // is a searchable reply, but projected image placeholders are text.
            if reply && text.is_empty() {
                continue;
            }
            let text: Arc<str> = text.into();
            let counterpart = if reply {
                prompt.map(|index| {
                    let prompt = &mut passages[index];
                    prompt.counterpart = Some(Arc::clone(&text));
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
        let prompt_count = rows.iter().filter(|row| !is_reply(row)).count();
        let mut picker = Self::with_candidates(Source::PiConversation, rows.into());
        picker.pi_search = Some(Search {
            prompt_count,
            ranked: Vec::new(),
            hidden_reply: None,
        });
        let matches = std::mem::take(&mut picker.matches);
        picker.matches = picker.scope_exchange_matches(matches);
        Some(picker)
    }

    pub(super) fn scope_exchange_matches(&mut self, matches: Vec<usize>) -> Vec<usize> {
        let (Some(search), Some(candidates)) = (&mut self.pi_search, &self.candidates) else {
            return matches;
        };
        search.ranked = matches;
        search.scoped(candidates, self.pi_replies)
    }

    pub(super) fn toggle_pi_replies(&mut self) {
        let (Some(search), Some(candidates)) = (&mut self.pi_search, &self.candidates) else {
            return;
        };
        self.acceptance = None;
        let selected = self.matches.get(self.selected).copied();
        let first = self.matches.get(self.first_visible).copied();
        self.pi_replies = !self.pi_replies;
        let reselect = if self.pi_replies {
            search.hidden_reply.take().or(selected)
        } else {
            search.hidden_reply = selected.filter(|&index| is_reply(&candidates[index]));
            selected
        };
        self.matches = search.scoped(candidates, self.pi_replies);
        let row = |index| {
            self.matches
                .iter()
                .position(|&candidate| candidate == index)
        };
        self.selected = reselect.and_then(row).unwrap_or_default();
        self.first_visible = first.and_then(row).unwrap_or_default().min(self.selected);
        if self.matches.get(self.selected).copied() != selected {
            self.preview.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::Input,
        workspace::{
            Effect, PickerPreview, Workspace,
            pi::transcript::{MAX_BLOCKS, SavedDisplay, SavedLayout, Transcript},
        },
    };
    use serde_json::{Value, json};

    fn history(messages: &[Value]) -> (Transcript, SavedLayout) {
        let mut transcript = Transcript::default();
        transcript
            .load_entries(messages.iter().enumerate().map(|(index, message)| {
                Ok((
                    index,
                    json!({"type":"message", "id":index.to_string(), "message":message}),
                ))
            }))
            .unwrap();
        let layout = SavedLayout {
            page: 0,
            total: 1,
            entries: 0..messages.len(),
            pre_compaction: 0,
        };
        (transcript, layout)
    }

    fn open(document: Document) -> Workspace {
        let mut workspace = Workspace::new(document);
        workspace.layout_panes(112, 33);
        for key in [' ', 'p', 'f'] {
            input(&mut workspace, Input::Char(key));
        }
        assert!(workspace.picker().is_some());
        workspace
    }

    fn input(workspace: &mut Workspace, key: Input) {
        if let Some(effect) = workspace.handle(key) {
            let Effect::Picker(request) = effect else {
                panic!("the conversation picker must not send a Pi request");
            };
            assert!(workspace.finish_picker(request.run()).is_none());
        }
    }

    fn counts(workspace: &Workspace) -> (usize, usize) {
        let picker = workspace.picker().unwrap();
        (picker.len(), picker.candidate_count())
    }

    fn passage_at(workspace: &Workspace, row: usize) -> &Passage {
        let Some(Target::PiExchange(passage)) = workspace.picker().unwrap().target(row) else {
            panic!("expected a conversation passage");
        };
        passage
    }

    fn selected_offset(workspace: &Workspace) -> usize {
        passage_at(workspace, workspace.picker().unwrap().selection()).offset
    }

    fn preview(workspace: &mut Workspace) -> String {
        let preview = workspace.next_picker_preview().unwrap().run();
        workspace.finish_picker_preview(preview);
        let Some(PickerPreview::Text { text, .. }) = workspace.picker().unwrap().prepared_preview()
        else {
            panic!("expected an exchange preview");
        };
        text.to_string()
    }

    #[test]
    fn tool_only_rounds_are_not_candidates_in_any_fold_mode() {
        let mut truncated = vec![Value::Null; MAX_BLOCKS + 1];
        truncated[0] = json!({"type":"toolCall", "id":"three", "name":"read", "arguments":{"path":"first.txt"}});
        let (mut transcript, layout) = history(&[
            json!({"role":"user", "content":"Inspect both paths"}),
            json!({"role":"assistant", "content":[
                {"type":"toolCall", "id":"one", "name":"read", "arguments":{"path":"first.txt"}}
            ]}),
            json!({"role":"toolResult", "toolName":"read", "toolCallId":"one", "content":"Recorded payload"}),
            json!({"role":"assistant", "content":[
                {"type":"text", "text":"  \n "},
                {"type":"thinking", "thinking":"Private reasoning"},
                {"type":"toolCall", "id":"two", "name":"read", "arguments":{"path":"missing.txt"}}
            ]}),
            json!({"role":"toolResult", "toolName":"read", "toolCallId":"two", "content":"Missing file", "isError":true}),
            json!({"role":"assistant", "content":"Only the first exists."}),
            json!({"role":"user", "content":"Read it again"}),
            json!({"role":"assistant", "content":truncated}),
            json!({"role":"toolResult", "toolName":"read", "toolCallId":"three", "content":"Recorded payload"}),
        ]);
        for (index, display) in ["collapsed", "summary", "expanded"].into_iter().enumerate() {
            let mut document = if index == 0 {
                transcript.render_saved(&layout).unwrap()
            } else {
                transcript
                    .change_saved_display(&layout, SavedDisplay::Tools(None))
                    .unwrap()
            };
            if display == "expanded" {
                document = transcript
                    .change_saved_display(&layout, SavedDisplay::Thinking)
                    .unwrap();
            }
            let projection = document.snapshot().to_string();
            assert!(projection.contains("Message truncated in Den."));
            assert_eq!(projection.contains("Tools ·"), display == "summary");
            assert_eq!(
                projection.contains("Recorded payload"),
                display == "expanded"
            );
            assert_eq!(
                projection.contains("Private reasoning"),
                display == "expanded"
            );
            for document in [document, transcript.render(true).unwrap()] {
                let mut workspace = open(document);
                assert_eq!(counts(&workspace), (2, 2), "{display}");
                assert!(preview(&mut workspace).contains("No reply in this view yet."));
                input(&mut workspace, Input::Control('f'));
                assert_eq!(counts(&workspace), (3, 3), "{display}");
                let picker = workspace.picker().unwrap();
                assert_eq!(picker.label(0), Some("Read it again"));
                assert_eq!(picker.label(1), Some("Only the first exists."));
                assert_eq!(picker.label(2), Some("Inspect both paths"));
                input(&mut workspace, Input::Down);
                let exchange = preview(&mut workspace);
                assert!(exchange.contains("Inspect both paths"));
                assert!(exchange.contains("Only the first exists."));
                assert!(!exchange.contains("Recorded payload"));
                let offset = selected_offset(&workspace);
                input(&mut workspace, Input::Enter);
                assert!(workspace.picker().is_none());
                assert_eq!(workspace.view.cursor, offset);
            }
        }
    }

    #[test]
    fn toggling_scope_keeps_selected_candidate_and_does_not_restart_the_query() {
        let (transcript, _) = history(&[
            json!({"role":"user", "content":"Shared prompt"}),
            json!({"role":"assistant", "content":[
                {"type":"thinking", "thinking":"Synthetic reasoning"},
                {"type":"text", "text":"Interim note"},
                {"type":"toolCall", "id":"call", "name":"read", "arguments":{"path":"first.txt"}}
            ]}),
            json!({"role":"assistant", "content":"Shared reply"}),
            json!({"role":"user", "content":"Shared prompt"}),
            json!({"role":"assistant", "content":"Shared reply"}),
        ]);
        let mut workspace = open(transcript.render(false).unwrap());
        let Some(Effect::Picker(request)) = workspace.handle(Input::Paste("shared".into())) else {
            panic!("expected a filter request");
        };
        assert_eq!(counts(&workspace), (0, 2));
        assert!(workspace.handle(Input::Control('f')).is_none());
        assert_eq!(counts(&workspace), (0, 5));
        assert!(workspace.finish_picker(request.run()).is_none());
        assert_eq!(counts(&workspace), (4, 5));
        assert!(workspace.handle(Input::Control('f')).is_none());
        assert_eq!(counts(&workspace), (2, 2));
        input(&mut workspace, Input::Down);
        let prompt = selected_offset(&workspace);
        assert!(workspace.handle(Input::Control('f')).is_none());
        assert_eq!(selected_offset(&workspace), prompt);
        assert_eq!(workspace.picker().unwrap().query(), "shared");

        // The labels are intentionally duplicated: narrowing and expanding
        // must retain the candidate, not whatever now occupies its row/label.
        let picker = workspace.picker().unwrap();
        let first_reply = (0..picker.len())
            .find(|&row| passage_at(&workspace, row).reply)
            .unwrap();
        let steps = (first_reply + picker.len() - picker.selection()) % picker.len();
        for _ in 0..steps {
            input(&mut workspace, Input::Down);
        }
        let reply = selected_offset(&workspace);
        assert_ne!(reply, prompt);
        assert!(workspace.handle(Input::Control('f')).is_none());
        assert_ne!(selected_offset(&workspace), reply);
        assert!(workspace.handle(Input::Control('f')).is_none());
        assert_eq!(selected_offset(&workspace), reply);

        assert!(workspace.handle(Input::Control('f')).is_none());
        input(&mut workspace, Input::Down);
        let newly_selected = selected_offset(&workspace);
        assert!(workspace.handle(Input::Control('f')).is_none());
        assert_eq!(selected_offset(&workspace), newly_selected);

        input(&mut workspace, Input::Control('u'));
        input(&mut workspace, Input::Paste("interim note".into()));
        assert_eq!(counts(&workspace), (1, 5));
        let exchange = preview(&mut workspace);
        assert!(exchange.contains("Shared prompt"));
        assert!(exchange.contains("Interim note"));
        assert!(!exchange.contains("Shared reply"));
    }

    #[test]
    fn image_placeholders_are_searchable_in_prompts_and_replies() {
        let (transcript, layout) = history(&[
            json!({"role":"user", "content":[{"type":"image"}]}),
            json!({"role":"assistant", "content":[{"type":"image"}]}),
        ]);
        let mut workspace = open(transcript.render_saved(&layout).unwrap());
        input(&mut workspace, Input::Paste("image omitted".into()));
        assert_eq!(counts(&workspace), (1, 1));
        input(&mut workspace, Input::Control('f'));
        assert_eq!(counts(&workspace), (2, 2));
        let label = "[Image omitted from saved history]";
        assert_eq!(workspace.picker().unwrap().label(0), Some(label));
        assert_eq!(workspace.picker().unwrap().label(1), Some(label));
        assert_eq!(preview(&mut workspace).matches(label).count(), 2);
    }
}
