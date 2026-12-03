//! A bounded projection of native Pi message events, not a second history store.
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io,
};

use serde_json::Value;

use super::{super::tool_rows, brief};
use crate::document::{
    Document,
    rendered_markdown::{PI_ASSISTANT_HEADING, PI_USER_HEADING, render_conversation},
};

const MAX_HISTORY: usize = 400 * 1024;
const MAX_MESSAGE: usize = 64 * 1024;
const MAX_BLOCKS: usize = 256;
const MAX_TOOLS: usize = 16;

#[derive(Default)]
pub(super) struct Transcript {
    history: VecDeque<Section>,
    bytes: usize,
    older_omitted: bool,
    history_unavailable: bool,
    event_omitted: bool,
    live: BTreeMap<usize, Block>,
    opening: String,
    assistant_open: bool,
    live_bytes: usize,
    live_truncated: bool,
    tools: BTreeMap<String, String>,
    changed: bool,
}

struct Section {
    text: String,
    assistant_at: Option<u64>,
    tools: Vec<String>,
    stats: Option<String>,
}

impl Section {
    fn len(&self) -> usize {
        self.parts().map(str::len).sum()
    }

    fn parts(&self) -> impl Iterator<Item = &str> {
        (!self.text.is_empty())
            .then_some(self.text.as_str())
            .into_iter()
            .chain(self.tools.iter().map(String::as_str))
            .chain(self.stats.as_deref())
    }
}

struct Block {
    thinking: bool,
    text: String,
}

impl Transcript {
    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    pub(super) fn load(&mut self, messages: &Value) -> io::Result<()> {
        let messages = messages
            .as_array()
            .ok_or_else(|| io::Error::other("Pi returned no message list"))?;
        let mut history = VecDeque::new();
        let mut bytes = 0;
        for section in messages.iter().rev().filter_map(section) {
            bytes += section.len();
            if bytes > MAX_HISTORY {
                bytes -= section.len();
                self.older_omitted = true;
                break;
            }
            history.push_front(section);
        }
        // Startup can include an extension-started turn. Its earlier events are
        // already represented in the snapshot; subsequent events append normally.
        self.history = history;
        self.bytes = bytes;
        self.changed = true;
        Ok(())
    }

    pub(super) fn restore_turns(&mut self, mut saved: HashMap<u64, String>) {
        for section in self.history.iter_mut().rev() {
            if let Some(stats) = section.assistant_at.and_then(|at| saved.remove(&at))
                && section.stats.as_ref() != Some(&stats)
            {
                self.bytes += stats.len();
                self.bytes -= section.stats.replace(stats).as_ref().map_or(0, String::len);
                self.changed = true;
            }
        }
        self.trim();
    }

    pub(super) fn turn_stats(&mut self, assistant_at: Option<u64>, stats: String) {
        self.bytes += stats.len();
        if let Some(last) = self
            .history
            .back_mut()
            .filter(|last| assistant_at.is_some() && last.assistant_at == assistant_at)
        {
            self.bytes -= last.stats.replace(stats).as_ref().map_or(0, String::len);
        } else {
            self.history.push_back(Section {
                text: String::new(),
                assistant_at,
                tools: Vec::new(),
                stats: Some(stats),
            });
        }
        self.trim();
        self.changed = true;
    }

    fn trim(&mut self) {
        while self.bytes > MAX_HISTORY {
            let Some(removed) = self.history.pop_front() else {
                break;
            };
            self.bytes -= removed.len();
            self.older_omitted = true;
        }
    }

    pub(super) fn omit_history(&mut self) {
        self.history_unavailable = true;
        self.changed = true;
    }

    pub(super) fn omit_event(&mut self) {
        self.event_omitted = true;
        self.changed = true;
    }

    pub(super) fn settled(&mut self) {
        self.clear_live();
        self.tools.clear();
        self.changed = true;
    }

    fn clear_live(&mut self) {
        self.live.clear();
        self.opening.clear();
        self.assistant_open = false;
        self.live_bytes = 0;
        self.live_truncated = false;
    }

    pub(super) fn observe(&mut self, event: &Value) -> Option<String> {
        let message = &event["message"];
        let assistant = message["role"] == "assistant";
        match event["type"].as_str() {
            Some("message_start") if assistant => {
                self.clear_live();
                self.assistant_open = true;
                let (body, truncated) = message_body(message, true);
                self.opening = body;
                self.live_truncated = truncated;
            }
            Some("message_update") => self.delta(&event["assistantMessageEvent"]),
            Some("message_end") => {
                if assistant {
                    self.clear_live();
                }
                if let Some(section) = section(message) {
                    self.bytes += section.len();
                    self.history.push_back(section);
                    self.trim();
                }
                self.changed = true;
                return message["errorMessage"].as_str().map(brief);
            }
            Some("tool_execution_start") => {
                if let Some(id) = event["toolCallId"].as_str().filter(|id| id.len() <= 256)
                    && self.tools.len() < MAX_TOOLS
                {
                    let name = event["toolName"].as_str().unwrap_or_default();
                    self.tools
                        .insert(id.to_owned(), tool_rows::label(name, "running"));
                }
            }
            Some("tool_execution_end") => {
                if let Some(id) = event["toolCallId"].as_str() {
                    self.tools.remove(id);
                }
            }
            _ => return None,
        }
        self.changed = true;
        None
    }

    fn delta(&mut self, event: &Value) {
        let (thinking, replace, content) = match event["type"].as_str() {
            Some("text_start") => (false, true, ""),
            Some("thinking_start") => (true, true, ""),
            Some("text_delta") => (false, false, event["delta"].as_str().unwrap_or_default()),
            Some("thinking_delta") => (true, false, event["delta"].as_str().unwrap_or_default()),
            Some("text_end") => (false, true, event["content"].as_str().unwrap_or_default()),
            Some("thinking_end") => (true, true, event["content"].as_str().unwrap_or_default()),
            _ => return,
        };
        let Some(index) = event["contentIndex"]
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .filter(|&index| index < MAX_BLOCKS)
        else {
            self.live_truncated = true;
            return;
        };
        let block = self.live.entry(index).or_insert_with(|| Block {
            thinking,
            text: String::new(),
        });
        if replace {
            self.live_bytes -= block.text.len();
            block.text.clear();
        }
        block.thinking = thinking;
        let slice = clipped(content, MAX_MESSAGE.saturating_sub(self.live_bytes));
        block.text.push_str(slice);
        self.live_bytes += slice.len();
        self.live_truncated |= slice.len() < content.len();
    }

    pub(super) fn render(&self, busy: bool) -> io::Result<Document> {
        let heading = "# Pi\n\nEnter opens the draft. Ctrl-s sends. One turn at a time.";
        let (mut text, mut truncated) = (String::new(), self.live_truncated);
        for block in self.live.values().filter(|block| !block.text.is_empty()) {
            if block.thinking {
                truncated |= append(&mut text, "**Pi thinking**");
            }
            truncated |= append(&mut text, &block.text);
        }
        if text.is_empty() {
            text.clone_from(&self.opening);
        }
        let live = (self.assistant_open || !text.is_empty() || truncated)
            .then(|| formatted(PI_ASSISTANT_HEADING, &text, truncated));
        let running = || self.tools.values().map(String::as_str);
        let status = (busy && self.tools.is_empty()).then_some("*Pi is working…*");
        render_conversation(
            std::iter::once(heading)
                .chain(self.history_unavailable.then_some("*Saved history exceeds Den’s RPC limit. Open native Pi to read it. New messages are shown below.*"))
                .chain(self.older_omitted.then_some("*Older messages omitted. Full history stays in Pi.*"))
                .chain(self.event_omitted.then_some("*An oversized Pi event was omitted.*"))
                .chain(self.history.iter().flat_map(Section::parts))
                .chain(live.as_deref())
                .chain(running())
                .chain(status),
        ).or_else(|_| {
            let notice = "*Some transcript content omitted: Markdown exceeded Den’s rendering limits. Native Pi history is unaffected.*";
            let latest = live.is_none().then(|| self.history.back()).flatten().into_iter().flat_map(Section::parts);
            render_conversation([heading, notice].into_iter().chain(live.as_deref()).chain(latest).chain(running()).chain(status))
                .or_else(|_| render_conversation([heading, notice].into_iter().chain(running()).chain(status)))
        })
    }
}

fn section(message: &Value) -> Option<Section> {
    let role = match message["role"].as_str()? {
        "user" => PI_USER_HEADING,
        "assistant" => PI_ASSISTANT_HEADING,
        "toolResult" => {
            let (body, truncated) = message_body(message, false);
            let name = message["toolName"].as_str().unwrap_or_default();
            return Some(Section {
                text: tool_rows::result(name, message["isError"].as_bool(), [&*body], truncated),
                assistant_at: None,
                tools: Vec::new(),
                stats: None,
            });
        }
        _ => return None,
    };
    let (body, truncated) = message_body(message, false);
    let mut tools = Vec::new();
    if role == PI_ASSISTANT_HEADING
        && let Some(content) = message["content"].as_array()
    {
        for block in content
            .iter()
            .take(MAX_BLOCKS)
            .filter(|block| block["type"] == "toolCall")
        {
            if tools.len() == MAX_TOOLS {
                tools.push("*Additional tool calls omitted in Den.*".into());
                break;
            }
            tools.push(tool_rows::call(
                block["name"].as_str().unwrap_or_default(),
                block.get("arguments"),
            ));
        }
    }
    (!body.is_empty() || truncated || !tools.is_empty()).then(|| Section {
        text: formatted(role, &body, truncated),
        assistant_at: (role == PI_ASSISTANT_HEADING)
            .then(|| message["timestamp"].as_u64())
            .flatten(),
        tools,
        stats: None,
    })
}

fn formatted(heading: &str, body: &str, truncated: bool) -> String {
    let warning = if truncated {
        "*Message truncated in Den.*\n\n"
    } else {
        ""
    };
    format!("{heading}\n\n{warning}{body}")
}

fn message_body(message: &Value, live: bool) -> (String, bool) {
    let mut body = String::new();
    let mut truncated = false;
    if let Some(text) = message["content"].as_str() {
        truncated |= append(&mut body, text);
    } else if let Some(content) = message["content"].as_array() {
        truncated |= content.len() > MAX_BLOCKS;
        for block in content.iter().take(MAX_BLOCKS) {
            match block["type"].as_str() {
                Some("text") => {
                    truncated |= append(&mut body, block["text"].as_str().unwrap_or_default())
                }
                Some("thinking") if live => {
                    if let Some(text) = block["thinking"].as_str() {
                        truncated |= append(&mut body, "**Pi thinking**");
                        truncated |= append(&mut body, text);
                    }
                }
                Some("image") => truncated |= append(&mut body, "[Image omitted]"),
                _ => {}
            }
        }
    }
    if let Some(error) = message["errorMessage"].as_str() {
        truncated |= append(&mut body, &brief(error));
    }
    (body, truncated)
}

fn append(body: &mut String, text: &str) -> bool {
    let separator = if body.is_empty() { "" } else { "\n\n" };
    let slice = clipped(
        text,
        MAX_MESSAGE.saturating_sub(body.len() + separator.len()),
    );
    if !slice.is_empty() {
        body.push_str(separator);
        body.push_str(slice);
    }
    slice.len() != text.len()
}

fn clipped(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_deltas_are_visible_before_settlement_and_final_text_replaces_them() {
        let mut t = Transcript::default();
        t.observe(&json!({"type":"message_start", "message":{"role":"assistant", "content":[]}}));
        for delta in ["first", " + middle"] {
            t.observe(&json!({"type":"message_update", "assistantMessageEvent":{"type":"text_delta", "contentIndex":0, "delta":delta}}));
        }
        assert!(
            t.render(true)
                .unwrap()
                .snapshot()
                .to_string()
                .contains("first + middle")
        );
        t.observe(&json!({"type":"message_end", "message":{"role":"assistant", "content":"final answer"}}));
        t.settled();
        let text = t.render(false).unwrap().snapshot().to_string();
        assert!(text.contains("final answer"));
        assert!(!text.contains("middle"));
    }

    #[test]
    fn speaker_headers_are_styled_before_the_first_assistant_delta() {
        use crate::document::rendered_markdown::Mark;
        let mut transcript = Transcript::default();
        transcript.observe(
            &json!({"type":"message_end", "message":{"role":"user", "content":"question"}}),
        );
        transcript.observe(
            &json!({"type":"message_start", "message":{"role":"assistant", "content":[]}}),
        );
        let document = transcript.render(true).unwrap();
        let text = document.snapshot().to_string();
        let markdown = document.rendered_markdown().unwrap();
        for (heading, mark) in [("━━ You", Mark::PiUser), ("━━ Pi", Mark::PiAssistant)] {
            let offset = text.find(heading).unwrap();
            assert_ne!(markdown.marks_at(offset) & mark as u8, 0);
        }
        assert_eq!(markdown.marks_at(text.find("question").unwrap()), 0);
    }

    #[test]
    fn markdown_projection_failure_does_not_hide_later_activity() {
        let mut t = Transcript::default();
        let body = format!(
            "| {} | b |\n|---|---|\n{}",
            "a".repeat(16_384),
            "| x | y |\n".repeat(150)
        );
        t.load(&json!([{"role":"assistant", "content":body}]))
            .unwrap();
        let first = t.render(false).unwrap().snapshot().to_string();
        assert!(first.contains("Markdown exceeded"));
        t.observe(&json!({"type":"message_update", "assistantMessageEvent":{"type":"text_delta", "contentIndex":0, "delta":"new reply"}}));
        let live = t.render(true).unwrap().snapshot().to_string();
        assert!(live.contains("new reply") && live.contains("Markdown exceeded"));
    }

    #[test]
    fn clipping_is_visible_and_respects_utf8() {
        let mut t = Transcript::default();
        let body = "日".repeat(MAX_MESSAGE / 2);
        let messages = vec![json!({"role":"assistant", "content":body}); 8];
        t.load(&json!(messages)).unwrap();
        let text = t.render(false).unwrap().snapshot().to_string();
        assert!(text.contains("Older messages omitted"));
        assert!(text.contains("Message truncated in Den"));
        assert!(t.bytes <= MAX_HISTORY);
    }
}
