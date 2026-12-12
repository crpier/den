//! A bounded projection of native Pi message events, not a second history store.
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io,
    sync::Arc,
};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    brief,
    tools::{Display, Outcome, Tool, tool_id},
};
mod projection;
pub(in crate::workspace) use projection::{SavedDisplay, SavedLayout};

const MAX_HISTORY: usize = 400 * 1024;
const MAX_MESSAGE: usize = 64 * 1024;
const MAX_ERROR: usize = 4096;
pub(in crate::workspace) const MAX_BLOCKS: usize = 256;
const MAX_TOOLS: usize = 16;
// Saved entries can include a full round of tool calls, beyond the live cap.
// Keys reserve distinct slots for calls, message metadata, and native thinking blocks.
const STRIDE: u64 = 1024;
const COMPACTION: u64 = MAX_BLOCKS as u64 + 1;
const ERROR: u64 = COMPACTION + 1;
const THINKING: u64 = ERROR + 1;
const SUMMARY: u64 = THINKING + MAX_BLOCKS as u64;

#[derive(Default)]
pub(in crate::workspace) struct Transcript {
    history: VecDeque<Section>,
    bytes: usize,
    older_omitted: bool,
    history_unavailable: bool,
    event_omitted: bool,
    live: Option<Section>,
    tools: BTreeMap<String, RunningTool>,
    sequence: u64,
    tool_layout: u64,
    display: Display,
    overrides: HashSet<u64>,
    thinking_expanded: bool,
    thinking_overrides: HashSet<u64>,
    compactions_expanded: HashSet<u64>,
    changed: bool,
}

struct Section {
    key: u64,
    native_id: Option<Arc<str>>,
    prompt_fingerprint: Option<[u8; 32]>,
    saved_position: Option<usize>,
    timestamp: Option<u64>,
    entry: Entry,
    stats: Option<String>,
}

enum Entry {
    Message(Message),
    Result {
        tool: Tool,
        outcome: Outcome,
        execution_only: bool,
    },
    Compaction(Compaction),
    CompactionError(String),
    Metrics,
}

#[derive(Default)]
struct Message {
    user: bool,
    blocks: BTreeMap<usize, Block>,
    block_bytes: usize,
    truncated: bool,
    error: Option<String>,
    calls: Vec<Call>,
}

struct Call {
    key: u64,
    tool: Tool,
}

struct RunningTool {
    key: u64,
    tool: Tool,
    output: Option<Outcome>,
}

#[derive(PartialEq, Eq)]
struct Block {
    thinking: bool,
    text: String,
}

struct Compaction {
    summary: String,
    truncated: bool,
    before: Option<u64>,
    after: Option<u64>,
}

impl Section {
    fn new(entry: Entry, timestamp: Option<u64>) -> Self {
        Self {
            key: 0,
            native_id: None,
            prompt_fingerprint: None,
            saved_position: None,
            timestamp,
            entry,
            stats: None,
        }
    }

    fn len(&self) -> usize {
        64 + self.native_id.as_ref().map_or(0, |id| id.len())
            + self.stats.as_ref().map_or(0, String::len)
            + match &self.entry {
                Entry::Message(message) => {
                    message.block_bytes
                        + message.blocks.len() * 48
                        + message.error.as_ref().map_or(0, String::len)
                        + message
                            .calls
                            .iter()
                            .map(|call| call.tool.len())
                            .sum::<usize>()
                }
                Entry::Result { tool, outcome, .. } => tool.len() + outcome.len(),
                Entry::Compaction(compaction) => compaction.summary.len(),
                Entry::CompactionError(error) => error.len(),
                Entry::Metrics => 0,
            }
    }

    fn user(&self) -> bool {
        matches!(&self.entry, Entry::Message(message) if message.user)
    }

    fn assistant_at(&self) -> Option<u64> {
        match &self.entry {
            Entry::Message(message) if !message.user => self.timestamp,
            Entry::Metrics => self.timestamp,
            _ => None,
        }
    }

    fn calls(&self) -> &[Call] {
        match &self.entry {
            Entry::Message(message) => &message.calls,
            _ => &[],
        }
    }

    fn origin(&self) -> Option<Origin<'_>> {
        match &self.entry {
            Entry::Message(message) => Some(Origin::Message(message.user, self.timestamp?)),
            Entry::Result { tool, .. } if !tool.id.is_empty() => Some(Origin::Tool(&tool.id)),
            Entry::Compaction(compaction) => {
                Some(Origin::Compaction(&compaction.summary, compaction.before))
            }
            _ => None,
        }
    }

    fn set_call_keys(&mut self, mut lookup: impl FnMut(&str) -> Option<u64>) {
        if let Entry::Message(message) = &mut self.entry {
            for (index, call) in message.calls.iter_mut().enumerate() {
                call.key = lookup(&call.tool.id).unwrap_or(self.key + index as u64 + 1);
            }
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
enum Origin<'a> {
    Message(bool, u64),
    Tool(&'a str),
    Compaction(&'a str, Option<u64>),
}

enum NativeSource {
    Live,
    Saved,
}

impl Transcript {
    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn new_key(&mut self) -> u64 {
        self.sequence += STRIDE;
        self.sequence
    }

    pub(in crate::workspace) fn load(&mut self, messages: &Value) -> io::Result<()> {
        let messages = list(messages, "Pi returned no message list")?;
        self.replace_history(
            messages
                .iter()
                .rev()
                .filter_map(|value| section(value, NativeSource::Live)),
            Some(MAX_HISTORY),
        );
        Ok(())
    }

    /// Load a bounded, chronological slice of the saved active branch, including
    /// any neighbouring entries needed to associate calls with their results.
    pub(in crate::workspace) fn load_entries(
        &mut self,
        entries: impl IntoIterator<Item = io::Result<(usize, Value)>>,
    ) -> io::Result<()> {
        let mut sections = Vec::new();
        for entry in entries {
            let (position, entry) = entry?;
            let section = match entry["type"].as_str() {
                Some("message") => section(&entry["message"], NativeSource::Saved),
                Some("compaction") => {
                    let summary = entry["summary"].as_str().unwrap_or_default();
                    let compaction = Compaction::with_summary(&entry, summary);
                    Some(Section::new(Entry::Compaction(compaction), None))
                }
                _ => None,
            };
            if let Some(mut section) = section {
                section.native_id = entry["id"].as_str().map(Arc::from);
                section.saved_position = Some(position);
                sections.push(section);
            }
        }
        // The saved page reader bounds input independently. The live byte cap
        // must not drop the oldest entries of an already selected page.
        self.replace_history(sections.into_iter().rev(), None);
        self.compactions_expanded
            .extend(self.history.iter().filter_map(|section| {
                matches!(section.entry, Entry::Compaction(_)).then_some(section.key + COMPACTION)
            }));
        Ok(())
    }

    fn replace_history(
        &mut self,
        newest_first: impl Iterator<Item = Section>,
        byte_limit: Option<usize>,
    ) {
        let old = std::mem::take(&mut self.history);
        let native: HashMap<_, _> = old
            .iter()
            .filter_map(|section| Some((section.native_id.as_deref()?, section)))
            .collect();
        let mut origins = HashMap::new();
        for section in &old {
            if let Some(origin) = section.origin() {
                // A timestamp or tool ID is not a native entry ID. Do not match ambiguous origins.
                origins
                    .entry(origin)
                    .and_modify(|previous| *previous = None)
                    .or_insert(Some(section));
            }
        }
        let mut used = HashSet::new();
        self.bytes = 0;
        self.older_omitted = false;
        self.history_unavailable = false;
        for mut section in newest_first {
            let previous = section
                .native_id
                .as_deref()
                .and_then(|id| native.get(id).copied())
                .or_else(|| {
                    origins
                        .get(&section.origin()?)
                        .copied()
                        .flatten()
                        .filter(|previous| {
                            section.native_id.is_none() || previous.native_id.is_none()
                        })
                })
                .filter(|previous| used.insert(previous.key));
            section.key = previous.map_or_else(|| self.new_key(), |previous| previous.key);
            if let Some(previous) = previous {
                section.stats.clone_from(&previous.stats);
                if section.native_id.is_none() {
                    section.native_id.clone_from(&previous.native_id);
                }
                if let (Entry::Compaction(next), Entry::Compaction(was)) =
                    (&mut section.entry, &previous.entry)
                {
                    next.after = next.after.or(was.after);
                }
            }
            section.set_call_keys(|id| {
                if id.is_empty() {
                    return None;
                }
                previous
                    .and_then(|section| section.calls().iter().find(|call| call.tool.id == id))
                    .map(|call| call.key)
                    .or_else(|| self.tools.get(id).map(|tool| tool.key))
                    .or_else(|| {
                        origins
                            .get(&Origin::Tool(id))
                            .copied()
                            .flatten()
                            .map(|section| section.key)
                    })
            });
            let len = section.len();
            if byte_limit.is_some_and(|max| self.bytes + len > max) {
                self.older_omitted = true;
                break;
            }
            self.bytes += len;
            self.history.push_front(section);
        }
        if !old.is_empty() {
            self.layout_changed();
        }
        self.retain_folds();
        self.changed = true;
    }

    pub(super) fn restore_turns(&mut self, mut saved: HashMap<u64, String>) {
        for section in self.history.iter_mut().rev() {
            if let Some(stats) = section.assistant_at().and_then(|at| saved.remove(&at))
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
        if let Some(last) = self
            .history
            .back_mut()
            .filter(|last| assistant_at.is_some() && last.assistant_at() == assistant_at)
        {
            self.bytes += stats.len();
            self.bytes -= last.stats.replace(stats).as_ref().map_or(0, String::len);
            self.trim();
        } else {
            let mut section = Section::new(Entry::Metrics, assistant_at);
            section.stats = Some(stats);
            self.push(section);
        }
        self.changed = true;
    }

    fn push(&mut self, mut section: Section) {
        if section.key == 0 {
            section.key = self.new_key();
        }
        self.bytes += section.len();
        self.history.push_back(section);
        self.trim();
    }

    fn trim(&mut self) {
        let mut removed = false;
        while self.bytes > MAX_HISTORY {
            let Some(section) = self.history.pop_front() else {
                break;
            };
            self.bytes -= section.len();
            self.older_omitted = true;
            removed = true;
        }
        if removed {
            self.retain_folds();
        }
    }

    fn retain_folds(&mut self) {
        if self.overrides.is_empty()
            && self.thinking_overrides.is_empty()
            && self.compactions_expanded.is_empty()
        {
            return;
        }
        let mut keys = HashSet::new();
        for section in self.history.iter().chain(self.live.iter()) {
            keys.insert(section.key);
            keys.extend(section.calls().iter().map(|call| call.key));
        }
        keys.extend(self.tools.values().map(|running| running.key));
        self.overrides.retain(|key| {
            *key == SUMMARY
                || keys.contains(key)
                || keys.contains(&(key / STRIDE * STRIDE))
                || key
                    .checked_sub(SUMMARY)
                    .is_some_and(|base| keys.contains(&base))
        });
        self.thinking_overrides
            .retain(|key| keys.contains(&(key / STRIDE * STRIDE)));
        self.compactions_expanded
            .retain(|key| keys.contains(&(key - COMPACTION)));
    }

    pub(super) fn change_tools(&mut self, key: Option<u64>) {
        if let Some(key) = key {
            let slot = key % STRIDE;
            let base = key - slot;
            if slot == COMPACTION
                && self.history.iter().any(|section| {
                    section.key == base && matches!(section.entry, Entry::Compaction(_))
                })
            {
                toggle(&mut self.compactions_expanded, key);
            } else if (THINKING..THINKING + MAX_BLOCKS as u64).contains(&slot)
                && self
                    .history
                    .iter()
                    .chain(self.live.iter())
                    .any(|section| section.key == base)
            {
                toggle(&mut self.thinking_overrides, key);
            } else if key == SUMMARY
                || self.history.iter().any(|section| {
                    section.key == key
                        || section.key + SUMMARY == key
                        || section.calls().iter().any(|call| call.key == key)
                })
                || self.tools.values().any(|tool| tool.key == key)
            {
                toggle(&mut self.overrides, key);
            }
        } else {
            self.display.cycle();
            self.overrides.clear();
        }
        self.layout_changed();
    }

    pub(super) fn toggle_thinking(&mut self) {
        self.thinking_expanded = !self.thinking_expanded;
        self.thinking_overrides.clear();
        self.layout_changed();
    }

    pub(in crate::workspace) fn tool_display_feedback(&self) -> &'static str {
        match self.display {
            Display::Collapsed => "Tools: collapsed",
            Display::Summary => "Tools: summary",
            Display::Expanded => "Tools: expanded",
        }
    }

    pub(in crate::workspace) fn thinking_display_feedback(&self) -> &'static str {
        if self.thinking_expanded {
            "Thinking text: shown"
        } else {
            "Thinking text: collapsed"
        }
    }

    fn layout_changed(&mut self) {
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
        self.live = None;
        // If Pi never reported a result, keep only the partial it actually exposed.
        let mut unfinished: Vec<_> = std::mem::take(&mut self.tools).into_values().collect();
        unfinished.sort_unstable_by_key(|tool| tool.key);
        for RunningTool { key, tool, output } in unfinished {
            let outcome = output.unwrap_or_else(|| Outcome::parse(&Value::Null, false, true, 0));
            let mut section = Section::new(
                Entry::Result {
                    tool,
                    outcome,
                    execution_only: true,
                },
                None,
            );
            section.key = key;
            self.push(section);
        }
        self.retain_folds();
        self.changed = true;
    }

    pub(super) fn compaction_failed(&mut self, reason: &str) {
        self.push(Section::new(
            Entry::CompactionError(error_text(reason)),
            None,
        ));
        self.changed = true;
    }

    pub(super) fn observe(&mut self, event: &Value) -> Option<String> {
        let message = &event["message"];
        match event["type"].as_str() {
            Some("message_start") if message["role"] == "assistant" => {
                let mut live = section(message, NativeSource::Live)
                    .unwrap_or_else(|| Section::new(Entry::Message(Message::default()), None));
                live.key = self.new_key();
                self.live = Some(live);
            }
            Some("message_update") => self.delta(&event["assistantMessageEvent"]),
            Some("message_end") => {
                self.record_message(message);
                self.changed = true;
                return message["errorMessage"].as_str().map(brief);
            }
            Some("tool_execution_start") => self.start_tool(event),
            Some("tool_execution_update") => self.update_tool(event),
            Some("tool_execution_end") => self.finish_tool(event),
            Some("compaction_end") if event["aborted"] != true => {
                if let Some(compaction) = Compaction::parse(&event["result"]) {
                    self.push(Section::new(Entry::Compaction(compaction), None));
                }
            }
            _ => return None,
        }
        self.changed = true;
        None
    }

    fn record_message(&mut self, message: &Value) {
        let live = if message["role"] == "assistant" {
            self.live.take()
        } else {
            None
        };
        let Some(mut section) = section(message, NativeSource::Live) else {
            return;
        };
        section.key = live
            .as_ref()
            .map_or_else(|| self.new_key(), |live| live.key);
        if let Entry::Result { tool, outcome, .. } = &mut section.entry
            && !tool.id.is_empty()
        {
            let previous = self.current_result(&tool.id);
            if let Some(RunningTool {
                key,
                tool: running,
                output,
            }) = self.tools.remove(&tool.id)
            {
                section.key = key;
                *tool = running;
                if let Some(mut output) = output {
                    outcome.reuse_missing(&mut output);
                }
            }
            if let Some(index) = previous {
                let old = &mut self.history[index];
                section.key = old.key;
                self.bytes -= old.len();
                if let Entry::Result {
                    tool: prior,
                    outcome: output,
                    execution_only,
                } = &mut old.entry
                {
                    if *execution_only {
                        std::mem::swap(tool, prior);
                    }
                    outcome.reuse_missing(output);
                }
                self.bytes += section.len();
                *old = section;
                self.trim();
                return;
            }
        }
        section.set_call_keys(|id| {
            self.tools
                .get(id)
                .map(|running| running.key)
                .or_else(|| self.current_result(id).map(|index| self.history[index].key))
        });
        self.push(section);
    }

    fn current_turn(&self) -> impl Iterator<Item = (usize, &Section)> {
        self.history
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, section)| !section.user())
    }

    fn current_result(&self, id: &str) -> Option<usize> {
        if id.is_empty() {
            return None;
        }
        self.current_turn()
            .find_map(|(index, section)| match &section.entry {
                Entry::Result { tool, .. } if tool.id == id => Some(index),
                _ => None,
            })
    }

    fn start_tool(&mut self, event: &Value) {
        let id = tool_id(&event["toolCallId"]);
        if id.is_empty()
            || self.tools.len() >= MAX_TOOLS
            || self.tools.contains_key(id)
            || self.current_result(id).is_some()
        {
            return;
        }
        let key = self
            .current_turn()
            .flat_map(|(_, section)| section.calls())
            .find(|call| call.tool.id == id)
            .map(|call| call.key);
        let key = key.unwrap_or_else(|| self.new_key());
        let tool = Tool::call(&event["toolCallId"], &event["toolName"], &event["args"]);
        self.tools.insert(
            id.to_owned(),
            RunningTool {
                key,
                tool,
                output: None,
            },
        );
    }

    fn update_tool(&mut self, event: &Value) {
        let id = tool_id(&event["toolCallId"]);
        if event["partialResult"].is_null() || !self.tools.contains_key(id) {
            return;
        }
        let used = self
            .tools
            .iter()
            .filter(|(candidate, _)| candidate.as_str() != id)
            .filter_map(|(_, tool)| tool.output.as_ref())
            .map(Outcome::len)
            .sum::<usize>();
        if let Some(tool) = self.tools.get_mut(id) {
            // RPC provides a tool-defined snapshot, not an appendable universal delta.
            let output = Outcome::parse(
                &event["partialResult"],
                false,
                true,
                MAX_MESSAGE.saturating_sub(used),
            );
            if output.has_payload() {
                tool.output = Some(output);
            }
        }
    }

    fn finish_tool(&mut self, event: &Value) {
        let id = tool_id(&event["toolCallId"]);
        if !self.tools.contains_key(id) {
            self.start_tool(event);
        }
        let Some(RunningTool { key, tool, output }) = self.tools.remove(id) else {
            return;
        };
        let mut outcome = Outcome::parse(
            &event["result"],
            event["isError"] == true,
            false,
            MAX_MESSAGE,
        );
        if let Some(mut output) = output {
            outcome.reuse_missing(&mut output);
        }
        let mut section = Section::new(
            Entry::Result {
                tool,
                outcome,
                execution_only: true,
            },
            None,
        );
        section.key = key;
        self.push(section);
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
        if self.live.is_none() {
            let mut live = Section::new(Entry::Message(Message::default()), None);
            live.key = self.new_key();
            self.live = Some(live);
        }
        let Some(Section {
            entry: Entry::Message(message),
            ..
        }) = &mut self.live
        else {
            return;
        };
        let Some(index) = event["contentIndex"]
            .as_u64()
            .filter(|&i| i < MAX_BLOCKS as u64)
        else {
            message.truncated = true;
            return;
        };
        message.write(index as usize, thinking, replace, content);
    }
}

impl Message {
    fn write(&mut self, index: usize, thinking: bool, replace: bool, content: &str) {
        if content.is_empty() && !self.blocks.contains_key(&index) {
            return;
        }
        let block = self.blocks.entry(index).or_insert_with(|| Block {
            thinking,
            text: String::new(),
        });
        if replace {
            self.block_bytes -= block.text.len();
            block.text.clear();
        }
        block.thinking = thinking;
        let prefix = clipped(content, MAX_MESSAGE.saturating_sub(self.block_bytes));
        block.text.push_str(prefix);
        self.block_bytes += prefix.len();
        self.truncated |= prefix.len() < content.len();
    }
}

impl Compaction {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self::with_summary(value, value["summary"].as_str()?))
    }

    fn with_summary(value: &Value, text: &str) -> Self {
        let summary = clipped(text, MAX_MESSAGE);
        Self {
            summary: summary.to_owned(),
            truncated: summary.len() < text.len(),
            before: value["tokensBefore"].as_u64(),
            after: value["estimatedTokensAfter"].as_u64(),
        }
    }
}

fn section(value: &Value, source: NativeSource) -> Option<Section> {
    let saved = matches!(source, NativeSource::Saved);
    let timestamp = value["timestamp"].as_u64();
    let entry = match value["role"].as_str()? {
        role @ ("user" | "assistant") => {
            let mut message = Message {
                user: role == "user",
                error: value["errorMessage"].as_str().map(error_text),
                ..Message::default()
            };
            if let Some(text) = value["content"].as_str() {
                message.write(0, false, true, text);
            }
            if let Some(blocks) = value["content"].as_array() {
                message.truncated |= blocks.len() > MAX_BLOCKS;
                for (index, block) in blocks.iter().take(MAX_BLOCKS).enumerate() {
                    match block["type"].as_str() {
                        Some("text") => message.write(
                            index,
                            false,
                            true,
                            block["text"].as_str().unwrap_or_default(),
                        ),
                        Some("thinking") if !message.user => message.write(
                            index,
                            true,
                            true,
                            block["thinking"].as_str().unwrap_or_default(),
                        ),
                        Some("image") => message.write(
                            index,
                            false,
                            true,
                            if saved {
                                "[Image omitted from saved history]"
                            } else {
                                "[Image omitted]"
                            },
                        ),
                        Some("toolCall")
                            if !message.user && (saved || message.calls.len() < MAX_TOOLS) =>
                        {
                            let parse = if saved { Tool::saved_call } else { Tool::call };
                            let tool = parse(&block["id"], &block["name"], &block["arguments"]);
                            message.calls.push(Call { key: 0, tool });
                        }
                        Some("toolCall") if !message.user => message.truncated = true,
                        _ => {}
                    }
                }
            }
            Entry::Message(message)
        }
        "toolResult" => Entry::Result {
            tool: Tool::call(&value["toolCallId"], &value["toolName"], &Value::Null),
            outcome: Outcome::parse(value, value["isError"] == true, false, MAX_MESSAGE),
            execution_only: false,
        },
        "compactionSummary" => Entry::Compaction(Compaction::parse(value)?),
        _ => return None,
    };
    let mut section = Section::new(entry, timestamp);
    if !saved && section.user() {
        section.prompt_fingerprint = prompt_fingerprint(value);
    }
    Some(section)
}

/// Live RPC returns messages without session entry IDs. Match their full
/// content and timestamp against the verified native branch, never a clipped
/// rendered label or timestamp alone.
pub(in crate::workspace) fn prompt_fingerprint(message: &Value) -> Option<[u8; 32]> {
    let identity = (message["timestamp"].as_u64()?, message.get("content")?);
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &identity).ok()?;
    Some(digest.finalize().into())
}

fn error_text(error: &str) -> String {
    let prefix = clipped(error, MAX_ERROR);
    if prefix.len() < error.len() {
        format!("{prefix}…\nError text clipped by Den.")
    } else {
        prefix.to_owned()
    }
}

fn list<'a>(value: &'a Value, error: &'static str) -> io::Result<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(error))
}

fn toggle(set: &mut HashSet<u64>, key: u64) {
    if !set.remove(&key) {
        set.insert(key);
    }
}

pub(super) fn clipped(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests;
