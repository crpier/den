//! A bounded projection of native Pi message events, not a second history store.
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io,
};

use serde_json::Value;

use super::{
    brief,
    tools::{Display, Tool},
};
use crate::document::{
    Document,
    rendered_markdown::{PI_ASSISTANT_HEADING, PI_USER_HEADING, PiBlock, render_pi_sections},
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
    tools: BTreeMap<String, (u64, Tool)>,
    sequence: u64,
    tool_layout: u64,
    display: Display,
    overrides: HashSet<u64>,
    changed: bool,
}

struct Section {
    text: String,
    assistant_at: Option<u64>,
    tools: Vec<Tool>,
    stats: Option<String>,
    key: u64,
    user: bool,
}

impl Section {
    fn len(&self) -> usize {
        64 + self.text.len()
            + self.tools.iter().map(Tool::len).sum::<usize>()
            + self.stats.as_ref().map_or(0, String::len)
    }
}

type Rows<'a> = Vec<(Option<PiBlock>, Cow<'a, str>)>;

fn text_row<'a>(rows: &mut Rows<'a>, block: Option<PiBlock>, text: &'a str) {
    if !text.is_empty() {
        rows.push((block, text.into()));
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
        for section in &mut history {
            self.sequence += 32;
            section.key = self.sequence;
        }
        self.overrides.clear();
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
            self.sequence += 32;
            self.bytes += 64;
            self.history.push_back(Section {
                text: String::new(),
                assistant_at,
                tools: Vec::new(),
                stats: Some(stats),
                key: self.sequence,
                user: false,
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
        let first = self
            .history
            .front()
            .map_or(self.sequence, |section| section.key);
        self.overrides.retain(|&key| key >= first);
    }

    pub(super) fn change_tools(&mut self, key: Option<u64>) {
        if let Some(key) = key {
            let first = self.history.front().map_or(0, |section| section.key);
            if (first..=self.sequence + MAX_TOOLS as u64).contains(&key)
                && !self.overrides.remove(&key)
            {
                self.overrides.insert(key);
            }
        } else {
            self.display.cycle();
            self.overrides.clear();
        }
        self.tool_layout = self.tool_layout.wrapping_add(1);
        self.changed = true;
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
                if let Some(mut section) = section(message) {
                    self.sequence += 32;
                    section.key = self.sequence;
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
                    self.sequence += 32;
                    self.tools.insert(
                        id.to_owned(),
                        (
                            self.sequence,
                            Tool::call(&event["toolCallId"], &event["toolName"], &event["args"]),
                        ),
                    );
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
        let heading = "# Pi";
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
        let status = (busy && self.tools.is_empty()).then_some("*Pi is working…*");
        let mut rows = Vec::new();
        for text in [Some(heading),
            self.history_unavailable.then_some("*Saved history exceeds Den’s RPC limit. Open native Pi to read it. New messages are shown below.*"),
            self.older_omitted.then_some("*Older messages omitted. Full history stays in Pi.*"),
            self.event_omitted.then_some("*An oversized Pi event was omitted.*"),
        ].into_iter().flatten() { text_row(&mut rows, None, text); }
        let history: Vec<_> = self.history.iter().collect();
        let mut turns = history.chunk_by(|_, next| !next.user).peekable();
        while let Some(turn) = turns.next() {
            self.turn_rows(&mut rows, turn, turns.peek().is_none());
        }
        if history.is_empty() {
            self.turn_rows(&mut rows, &[], true);
        }
        if let Some(text) = live.as_deref() {
            text_row(&mut rows, Some(PiBlock::Live), text);
        }
        if let Some(status) = status {
            text_row(&mut rows, None, status);
        }
        render_pi_sections(rows.iter().map(|(key, text)| (*key, text.as_ref())), self.tool_layout).or_else(|_| {
            let notice = "*Some transcript content omitted: Markdown exceeded Den’s rendering limits. Native Pi history is unaffected.*";
            let latest = live.is_none().then(|| self.history.back()).flatten();
            let recent = [heading, notice].into_iter().chain(live.as_deref())
                .chain(latest.map(|section| section.text.as_str())).chain(status);
            render_pi_sections(recent.map(|text| (None, text)), self.tool_layout)
                .or_else(|_| render_pi_sections([heading, notice].into_iter().chain(status).map(|text| (None, text)), self.tool_layout))
        })
    }

    fn turn_rows<'a>(&'a self, rows: &mut Rows<'a>, turn: &[&'a Section], last: bool) {
        let results: HashMap<_, _> = turn
            .iter()
            .flat_map(|section| &section.tools)
            .filter(|tool| tool.is_result() && !tool.id.is_empty())
            .map(|tool| (tool.id.as_str(), tool))
            .collect();
        let calls: HashSet<_> = turn
            .iter()
            .flat_map(|section| &section.tools)
            .filter(|tool| !tool.is_result() && !tool.id.is_empty())
            .map(|tool| tool.id.as_str())
            .collect();
        let visible = |tool: &&Tool| !tool.is_result() || !calls.contains(tool.id.as_str());
        let live = self.tools.values().filter(|(_, tool)| {
            last && !calls.contains(tool.id.as_str()) && !results.contains_key(tool.id.as_str())
        });
        let summary_key = turn.first().map_or(0, |section| section.key);
        let summarizing = matches!(self.display, Display::Summary);
        let open = !summarizing || self.overrides.contains(&summary_key);
        let mut summary = summarizing
            .then(|| {
                tool_summary(
                    turn.iter()
                        .flat_map(|section| &section.tools)
                        .filter(visible)
                        .chain(live.clone().map(|(_, tool)| tool)),
                    &results,
                    last.then_some(&self.tools),
                    open,
                )
            })
            .flatten();
        for section in turn {
            text_row(rows, Some(PiBlock::Message(section.key)), &section.text);
            for (index, tool) in section
                .tools
                .iter()
                .enumerate()
                .filter(|(_, tool)| visible(tool))
            {
                if let Some(summary) = summary.take() {
                    rows.push((Some(PiBlock::Summary(summary_key)), summary.into()));
                }
                if open {
                    let key = section.key + index as u64 + 1;
                    let expanded =
                        matches!(self.display, Display::Expanded) ^ self.overrides.contains(&key);
                    let result = results.get(tool.id.as_str()).copied();
                    let running = last && self.tools.contains_key(tool.id.as_str());
                    let block = PiBlock::Tool {
                        key,
                        turn: summary_key,
                        foldable: tool.name != "read",
                    };
                    rows.push((Some(block), tool.render(result, expanded, running).into()));
                }
            }
            if let Some(stats) = &section.stats {
                text_row(rows, Some(PiBlock::Metrics(section.key)), stats);
            }
        }
        if let Some(summary) = summary {
            rows.push((Some(PiBlock::Summary(summary_key)), summary.into()));
        }
        if open {
            for &(key, ref tool) in live {
                let block = PiBlock::Tool {
                    key,
                    turn: summary_key,
                    foldable: false,
                };
                rows.push((Some(block), tool.render(None, false, true).into()));
            }
        }
    }
}

fn tool_summary<'a>(
    tools: impl Iterator<Item = &'a Tool>,
    results: &HashMap<&str, &Tool>,
    live: Option<&BTreeMap<String, (u64, Tool)>>,
    open: bool,
) -> Option<String> {
    let (mut commands, mut reads, mut other, mut failed, mut running) = (0, 0, 0, 0, 0);
    for tool in tools {
        match tool.name.as_str() {
            "bash" => commands += 1,
            "read" => reads += 1,
            _ => other += 1,
        }
        let result = results.get(tool.id.as_str());
        failed += usize::from(tool.failed() || result.is_some_and(|result| result.failed()));
        running += usize::from(
            result.is_none()
                && !tool.is_result()
                && live.is_some_and(|live| live.contains_key(tool.id.as_str())),
        );
    }
    let categories = [
        (commands, "command", "commands"),
        (reads, "read", "reads"),
        (other, "other action", "other actions"),
        (failed, "failure", "failures"),
        (running, "running", "running"),
    ];
    let counts = categories
        .into_iter()
        .filter(|(count, _, _)| *count != 0)
        .map(|(count, single, plural)| {
            format!("{count} {}", if count == 1 { single } else { plural })
        })
        .collect::<Vec<_>>();
    (!counts.is_empty()).then(|| {
        format!(
            "{} **Tools · {}**",
            if open { '▾' } else { '▸' },
            counts.join(" · ")
        )
    })
}

fn section(message: &Value) -> Option<Section> {
    let role = match message["role"].as_str()? {
        "user" => PI_USER_HEADING,
        "assistant" => PI_ASSISTANT_HEADING,
        "toolResult" => {
            let (body, truncated) = if message["toolName"] == "read" {
                (String::new(), false)
            } else {
                message_body(message, false)
            };
            return Some(Section {
                text: String::new(),
                assistant_at: None,
                tools: vec![Tool::result(message, body, truncated)],
                stats: None,
                key: 0,
                user: false,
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
                break;
            }
            tools.push(Tool::call(
                &block["id"],
                &block["name"],
                &block["arguments"],
            ));
        }
    }
    (!body.is_empty() || truncated || !tools.is_empty()).then(|| Section {
        text: if role == PI_ASSISTANT_HEADING && body.is_empty() && !truncated {
            String::new()
        } else {
            formatted(role, &body, truncated)
        },
        assistant_at: (role == PI_ASSISTANT_HEADING)
            .then(|| message["timestamp"].as_u64())
            .flatten(),
        tools,
        stats: None,
        key: 0,
        user: role == PI_USER_HEADING,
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

pub(super) fn clipped(text: &str, limit: usize) -> &str {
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
    fn empty_transcript_shows_only_its_title() {
        let document = Transcript::default().render(false).unwrap();
        assert_eq!(document.snapshot().to_string().trim(), "Pi");
    }

    #[test]
    fn tool_folds_group_turns_and_never_render_read_contents() {
        let mut t = Transcript::default();
        t.load(&json!([
            {"role":"user","content":"first question"},
            {"role":"assistant","content":[
                {"type":"toolCall","id":"b","name":"bash","arguments":{"command":"echo hello\necho later","timeout":8}},
                {"type":"toolCall","id":"r","name":"read","arguments":{"path":"Cargo.toml","offset":2,"limit":3}}
            ]},
            {"role":"toolResult","toolCallId":"r","toolName":"read","content":"never show this content","isError":false},
            {"role":"toolResult","toolCallId":"b","toolName":"bash","content":"first line\n\nsecond line","isError":false},
            {"role":"assistant","content":"first answer"},
            {"role":"user","content":"second question"},
            {"role":"toolResult","toolCallId":"unpaired","toolName":"grep","content":"result","isError":true},
            {"role":"assistant","content":"second answer"}
        ])).unwrap();
        let text = |t: &Transcript| t.render(false).unwrap().snapshot().to_string();
        let collapsed = text(&t);
        assert_eq!(collapsed.matches("Tool: bash").count(), 1);
        assert!(collapsed.contains("Read Cargo.toml · finished · offset 2 · limit 3"));
        assert!(collapsed.contains("echo hello…") && !collapsed.contains("echo later"));
        t.change_tools(None);
        let doc = t.render(false).unwrap();
        let summaries = &doc.rendered_markdown().unwrap().pi_folds;
        assert_eq!(summaries.len(), 2);
        assert_eq!(doc.line_start(doc.line_of(summaries[0].0)), summaries[0].0);
        let summary = text(&t);
        assert!(summary.contains("Tools · 1 command · 1 read"));
        assert!(summary.contains("Tools · 1 other action · 1 failure"));
        assert!(!summary.contains("echo hello"));
        assert!(summary.contains("first answer") && summary.contains("second answer"));
        t.change_tools(Some(summaries[0].1));
        let doc = t.render(false).unwrap();
        let fold = doc.rendered_markdown().unwrap().pi_folds[1].1;
        t.change_tools(Some(fold));
        let expanded = text(&t);
        assert!(expanded.contains("Timeout: 8s") && expanded.contains("echo hello\necho later"));
        assert!(expanded.contains("first line\n\nsecond line"));
        assert!(!expanded.contains("never show this content"));
        t.change_tools(Some(fold));
        assert!(!text(&t).contains("second line"));
        t.change_tools(None);
        assert!(text(&t).contains("second line"));
        assert!(!text(&t).contains("never show this content"));
        t.change_tools(None);
        assert_eq!(collapsed, text(&t));
    }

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
