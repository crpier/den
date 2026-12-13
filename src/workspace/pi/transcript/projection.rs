//! Transcript rows and editor-facing anchors. Native records stay in the parent module.
use std::{collections::HashMap, io, ops::Range, sync::Arc};

use super::super::tools::{Display, Outcome, Tool};
use super::{
    COMPACTION, Call, Compaction, ERROR, Entry, Message, SUMMARY, Section, THINKING, Transcript,
};
use crate::document::{
    Document,
    rendered_markdown::{
        PI_ASSISTANT_HEADING, PI_USER_HEADING, PiBlock, PiEntryKind, PiFragment, PiSection, PiTone,
        render_pi_transcript,
    },
};

pub(in crate::workspace) struct SavedLayout {
    pub page: usize,
    pub total: usize,
    pub entries: Range<usize>,
    pub pre_compaction: usize,
}

#[derive(Clone, Copy)]
pub(in crate::workspace) enum SavedDisplay {
    Tools(Option<u64>),
    Thinking,
}

impl SavedLayout {
    fn contains(&self, section: &Section) -> bool {
        section
            .saved_position
            .is_some_and(|position| self.entries.contains(&position))
    }

    fn heading(&self, literal: bool) -> PiSection<'static> {
        let mut row = PiSection {
            block: Some(PiBlock::HistoryHeading),
            ..PiSection::default()
        };
        row.line(
            format!("Pi history · Page {}/{}", self.page + 1, self.total),
            PiTone::Tool,
        );
        if self.entries.start < self.pre_compaction {
            row.line("Includes pre-compaction entries", PiTone::Compaction);
        }
        if literal {
            row.line(
                "Showing plain text: Markdown exceeded the rendering limit",
                PiTone::Muted,
            );
        }
        row
    }

    fn footer(&self) -> PiSection<'static> {
        let mut row = PiSection {
            block: Some(PiBlock::HistoryFooter),
            ..PiSection::default()
        };
        row.line(
            if self.page + 1 == self.total {
                "Oldest saved page"
            } else {
                "Space Space B · Older"
            },
            PiTone::Muted,
        );
        if self.page > 0 {
            row.line(":pihistory newer · Newer", PiTone::Muted);
        }
        row.line(":pihistory live · Return to transcript", PiTone::Muted);
        row.line(
            "Saved snapshot · reopen from live to refresh",
            PiTone::Muted,
        );
        row
    }
}

impl Transcript {
    pub(in crate::workspace) fn render_saved(&self, layout: &SavedLayout) -> io::Result<Document> {
        let project = |literal| {
            let mut rows = vec![layout.heading(literal)];
            let history: Vec<_> = self.history.iter().collect();
            for turn in history.chunk_by(|_, next| !next.user()) {
                self.turn_rows(&mut rows, turn, false, Some(layout));
            }
            rows.push(layout.footer());
            if literal {
                for fragment in rows.iter_mut().flat_map(|row| &mut row.fragments) {
                    match fragment {
                        PiFragment::MessageBody { literal, .. } => *literal = true,
                        PiFragment::Markdown(text) => {
                            let (text, tone) = match *text {
                                PI_USER_HEADING | PI_ASSISTANT_HEADING => {
                                    (&text[3..], PiTone::Field)
                                }
                                _ => (*text, PiTone::Plain),
                            };
                            *fragment = PiFragment::Literal(text.into(), None, tone);
                        }
                        _ => {}
                    }
                }
            }
            render_pi_transcript(rows, self.tool_layout)
        };
        project(false).or_else(|_| project(true))
    }

    /// Keep a reader's global modes when installing another page. Fold keys
    /// belong to one page projection, so never copy its individual overrides.
    pub(in crate::workspace) fn inherit_saved_display(
        &mut self,
        previous: &Self,
        layout: &SavedLayout,
    ) -> io::Result<Option<Document>> {
        if self.display == previous.display && self.thinking_expanded == previous.thinking_expanded
        {
            return Ok(None);
        }
        self.display = previous.display;
        self.thinking_expanded = previous.thinking_expanded;
        self.render_saved(layout).map(Some)
    }

    pub(in crate::workspace) fn change_saved_display(
        &mut self,
        layout: &SavedLayout,
        change: SavedDisplay,
    ) -> io::Result<Document> {
        // If a display change exceeds the renderer's limits, retain the folds
        // that produced the still-visible document.
        let previous_layout = self.tool_layout;
        let changed = self.changed;
        let display = self.display;
        let tools = self.overrides.clone();
        let thinking = self.thinking_expanded;
        let thinking_folds = self.thinking_overrides.clone();
        let compactions = self.compactions_expanded.clone();
        match change {
            SavedDisplay::Tools(key) => self.change_tools(key),
            SavedDisplay::Thinking => self.toggle_thinking(),
        }
        let result = self.render_saved(layout);
        if result.is_err() {
            self.tool_layout = previous_layout;
            self.changed = changed;
            self.display = display;
            self.overrides = tools;
            self.thinking_expanded = thinking;
            self.thinking_overrides = thinking_folds;
            self.compactions_expanded = compactions;
        }
        result
    }

    pub(in crate::workspace) fn render(&self, busy: bool) -> io::Result<Document> {
        let mut document = self.render_live(busy)?;
        let fingerprints = self
            .history
            .iter()
            .filter_map(|section| Some((section.key, section.prompt_fingerprint?)))
            .collect();
        document.set_pi_prompt_fingerprints(&fingerprints);
        Ok(document)
    }

    fn render_live(&self, busy: bool) -> io::Result<Document> {
        let prefix = [
            Some("# Pi"),
            self.history_unavailable.then_some("*Saved history exceeds Den’s RPC limit. Open native Pi to read it. New messages are shown below.*"),
            self.older_omitted.then_some("*Older messages omitted. Full history stays in Pi.*"),
            self.event_omitted.then_some("*An oversized Pi event was omitted.*"),
        ];
        let mut rows: Vec<_> = prefix.into_iter().flatten().map(markdown).collect();
        let history: Vec<_> = self.history.iter().collect();
        let mut turns = history.chunk_by(|_, next| !next.user()).peekable();
        while let Some(turn) = turns.next() {
            self.turn_rows(&mut rows, turn, turns.peek().is_none(), None);
        }
        if history.is_empty() {
            self.turn_rows(&mut rows, &[], true, None);
        }
        let status = (busy && self.tools.is_empty()).then_some("*Pi is working…*");
        rows.extend(status.map(markdown));
        render_pi_transcript(rows, self.tool_layout).or_else(|_| {
            // A malformed/over-wide Markdown block must not stall later messages.
            let notice = "*Some transcript content omitted: Markdown exceeded Den’s rendering limits. Native Pi history is unaffected.*";
            let prefix = ["# Pi", notice];
            let mut rows: Vec<_> = prefix.into_iter().map(markdown).collect();
            if let Some(section) = self.live.as_ref().or_else(|| self.history.back()) {
                self.section_rows(&mut rows, section, None);
            }
            rows.extend(status.map(markdown));
            render_pi_transcript(rows, self.tool_layout).or_else(|_| {
                render_pi_transcript(prefix.into_iter().chain(status).map(markdown), self.tool_layout)
            })
        })
    }

    fn turn_rows<'a>(
        &'a self,
        rows: &mut Vec<PiSection<'a>>,
        turn: &[&'a Section],
        last: bool,
        saved: Option<&SavedLayout>,
    ) {
        let visible = |section: &Section| saved.is_none_or(|page| page.contains(section));
        let mut round = None;
        let sections: Vec<_> = turn
            .iter()
            .map(|&section| {
                if saved.is_some() {
                    // A tool ID can repeat in a later saved assistant round.
                    // Current live events keep their existing per-turn matching.
                    match &section.entry {
                        Entry::Message(message) if !message.user => round = Some(section.key),
                        Entry::Result { .. } => {}
                        _ => round = None,
                    }
                }
                (round, section)
            })
            .collect();
        let results: HashMap<_, _> = sections
            .iter()
            .filter_map(|&(round, section)| match &section.entry {
                Entry::Result { tool, outcome, .. } if !tool.id.is_empty() => {
                    Some(((round, tool.id.as_str()), outcome))
                }
                _ => None,
            })
            .collect();
        let calls: HashMap<_, _> = sections
            .iter()
            .flat_map(|&(round, section)| {
                section
                    .calls()
                    .iter()
                    .map(move |call| (round, section, call))
            })
            .filter(|(_, _, call)| !call.tool.id.is_empty())
            .map(|(round, section, call)| ((round, call.tool.id.as_str()), (section, &call.tool)))
            .collect();
        let live = last.then_some(&self.tools);
        let mut items: Vec<_> = live
            .into_iter()
            .flat_map(|tools| tools.values())
            .filter(|tool| {
                !calls.contains_key(&(None, tool.tool.id.as_str()))
                    && !results.contains_key(&(None, tool.tool.id.as_str()))
            })
            .collect();
        items.sort_unstable_by_key(|tool| tool.key);
        let turn_key = turn
            .iter()
            .find(|section| visible(section))
            .map_or(SUMMARY, |section| section.key + SUMMARY);
        let open = self.display != Display::Summary || self.overrides.contains(&turn_key);
        let hide_empty_headings = !open
            && (!items.is_empty()
                || sections.iter().any(|&(_, section)| {
                    visible(section)
                        && (!section.calls().is_empty()
                            || matches!(section.entry, Entry::Result { .. }))
                }));
        let mut hidden_messages = Vec::new();
        let mut cursor = ToolRows {
            summary_at: None,
            counts: ToolCounts::default(),
            open,
            turn_key,
            transcript: self,
        };
        for &(round, section) in sections.iter().filter(|(_, section)| visible(section)) {
            if saved.is_some_and(|page| {
                section.saved_position == Some(page.pre_compaction)
                    && page.pre_compaction > page.entries.start
            }) {
                let mut row = PiSection {
                    block: Some(PiBlock::HistoryBoundary),
                    ..PiSection::default()
                };
                row.line("── Retained by latest compaction ──", PiTone::Compaction);
                rows.push(row);
            }
            self.section_rows(
                rows,
                section,
                hide_empty_headings.then_some(&mut hidden_messages),
            );
            for Call { key, tool } in section.calls() {
                let recorded = results.get(&(round, tool.id.as_str())).copied();
                let running = live.and_then(|live| live.get(tool.id.as_str()));
                let outcome =
                    recorded.or_else(|| running.and_then(|running| running.output.as_ref()));
                cursor.call(
                    rows,
                    tool,
                    *key,
                    section.native_id.clone(),
                    outcome,
                    if running.is_some() && recorded.is_none() {
                        CallRow::Running
                    } else {
                        CallRow::Call
                    },
                );
            }
            if let Entry::Result { tool, outcome, .. } = &section.entry {
                let call = calls.get(&(round, tool.id.as_str()));
                if !call.is_some_and(|(caller, _)| visible(caller)) {
                    let (tool, row) = call.map_or((tool, CallRow::Call), |&(_, caller)| {
                        (caller, CallRow::Continuation)
                    });
                    cursor.call(
                        rows,
                        tool,
                        section.key,
                        section.native_id.clone(),
                        Some(outcome),
                        row,
                    );
                }
            }
            if let Some(stats) = &section.stats {
                let mut row = markdown(stats);
                row.block = Some(PiBlock::Metrics(section.key));
                rows.push(row);
            }
        }
        if last && let Some(live) = &self.live {
            self.section_rows(
                rows,
                live,
                hide_empty_headings.then_some(&mut hidden_messages),
            );
        }
        for tool in items {
            cursor.call(
                rows,
                &tool.tool,
                tool.key,
                None,
                tool.output.as_ref(),
                CallRow::Running,
            );
        }
        if self.display == Display::Summary
            && let Some(at) = cursor.summary_at
        {
            let mut summary = cursor.counts.row(turn_key, open);
            summary.hidden_messages = hidden_messages;
            rows.insert(at, summary);
        }
    }

    fn section_rows<'a>(
        &self,
        rows: &mut Vec<PiSection<'a>>,
        section: &'a Section,
        hidden_messages: Option<&mut Vec<u64>>,
    ) {
        let key = section.key;
        match &section.entry {
            Entry::Message(message) => {
                let empty_reply = || {
                    !message.user
                        && !message.truncated
                        && message.blocks.values().all(|block| {
                            if block.thinking {
                                block.text.is_empty()
                            } else {
                                block.text.trim().is_empty()
                            }
                        })
                };
                if let Some(hidden) = hidden_messages.filter(|_| empty_reply()) {
                    hidden.push(key);
                } else {
                    self.message_rows(rows, section, message);
                }
                if let Some(error) = message.error.as_deref() {
                    rows.push(error_row(
                        key + ERROR,
                        section.native_id.clone(),
                        "Pi error",
                        error,
                    ));
                }
            }
            Entry::Compaction(compaction) => rows.push(compaction.row(
                key + COMPACTION,
                section.native_id.clone(),
                self.compactions_expanded.contains(&(key + COMPACTION)),
            )),
            Entry::CompactionError(error) => rows.push(PiSection {
                block: Some(PiBlock::Error(key + ERROR)),
                entries: vec![(key + ERROR, PiEntryKind::Error, section.native_id.clone())],
                fragments: vec![PiFragment::Literal(
                    format!("Compaction: {error}").into(),
                    None,
                    PiTone::Trouble,
                )],
                ..PiSection::default()
            }),
            _ => {}
        }
    }

    fn message_rows<'a>(
        &self,
        rows: &mut Vec<PiSection<'a>>,
        section: &'a Section,
        message: &'a Message,
    ) {
        let key = section.key;
        let (heading, kind) = if message.user {
            (PI_USER_HEADING, PiEntryKind::User)
        } else {
            (PI_ASSISTANT_HEADING, PiEntryKind::Assistant)
        };
        let mut row = markdown(heading);
        row.block = Some(PiBlock::Message(key));
        row.entries.push((key, kind, section.native_id.clone()));
        if message.truncated {
            row.line("Message truncated in Den.", PiTone::Muted);
        }
        for (&index, block) in &message.blocks {
            if block.text.is_empty() {
                continue;
            }
            if block.thinking {
                let think = key + THINKING + index as u64;
                let open = self.thinking_expanded ^ self.thinking_overrides.contains(&think);
                if !row.fragments.is_empty() {
                    rows.push(row);
                }
                row = PiSection {
                    block: Some(PiBlock::Thinking(think)),
                    ..PiSection::default()
                };
                row.line(
                    if open {
                        "▾ Pi thinking"
                    } else {
                        "▸ Pi thinking"
                    },
                    PiTone::Thinking,
                );
                if open {
                    row.fragments.push(PiFragment::Markdown(&block.text));
                }
                rows.push(row);
                row = PiSection::default();
            } else {
                if row.block.is_none() {
                    row.block = Some(PiBlock::Body(key, index));
                }
                row.message_body(key, &block.text);
            }
        }
        if !row.fragments.is_empty() {
            rows.push(row);
        }
    }
}

struct ToolRows<'a> {
    transcript: &'a Transcript,
    counts: ToolCounts,
    summary_at: Option<usize>,
    open: bool,
    turn_key: u64,
}

enum CallRow {
    Call,
    Running,
    Continuation,
}

impl ToolRows<'_> {
    fn call<'a>(
        &mut self,
        rows: &mut Vec<PiSection<'a>>,
        tool: &'a Tool,
        key: u64,
        entry: Option<Arc<str>>,
        outcome: Option<&'a Outcome>,
        kind: CallRow,
    ) {
        let running = matches!(kind, CallRow::Running);
        self.summary_at.get_or_insert(rows.len());
        match tool.name.as_str() {
            "bash" => self.counts.commands += 1,
            "read" => self.counts.reads += 1,
            _ => self.counts.other += 1,
        }
        self.counts.failed += usize::from(outcome.is_some_and(|outcome| outcome.error));
        self.counts.running += usize::from(running);
        if self.open {
            let open = (self.transcript.display == Display::Expanded)
                ^ self.transcript.overrides.contains(&key);
            let mut row = tool.row(key, self.turn_key, entry, outcome, open, running);
            if matches!(kind, CallRow::Continuation)
                && let Some(PiFragment::Line(title)) = row.fragments.first_mut()
            {
                title.push((" · Call on older page".into(), PiTone::Muted));
            }
            rows.push(row);
        }
    }
}

#[derive(Default)]
struct ToolCounts {
    commands: usize,
    reads: usize,
    other: usize,
    failed: usize,
    running: usize,
}

impl ToolCounts {
    fn row(self, key: u64, open: bool) -> PiSection<'static> {
        use PiTone::*;
        let mut row = PiSection {
            block: Some(PiBlock::Summary(key)),
            ..PiSection::default()
        };
        if !open {
            row.entries.push((key, PiEntryKind::Tool, None));
            if self.failed > 0 {
                row.entries.push((key, PiEntryKind::Error, None));
            }
        }
        let mut title = vec![(if open { "▾ Tools" } else { "▸ Tools" }.into(), Tool)];
        for (count, single, plural, tone) in [
            (self.commands, "command", "commands", Muted),
            (self.reads, "read", "reads", Muted),
            (self.other, "other action", "other actions", Muted),
            (self.failed, "failure", "failures", Trouble),
            (self.running, "running", "running", Live),
        ] {
            if count > 0 {
                title.push((" · ".into(), Muted));
                title.push((
                    format!("{count} {}", if count == 1 { single } else { plural }).into(),
                    tone,
                ));
            }
        }
        row.fragments.push(PiFragment::Line(title));
        row
    }
}

impl Compaction {
    fn row(&self, key: u64, native_id: Option<Arc<str>>, open: bool) -> PiSection<'_> {
        use PiTone::*;
        let mut row = PiSection {
            block: Some(PiBlock::Compaction(key)),
            entries: vec![(key, PiEntryKind::Compaction, native_id)],
            ..PiSection::default()
        };
        let mut title = vec![(
            if open {
                "▾ Compaction"
            } else {
                "▸ Compaction"
            }
            .into(),
            Compaction,
        )];
        if let Some(before) = self.before {
            title.push((format!(" · {before} tokens before").into(), Muted));
        }
        if let Some(after) = self.after {
            title.push((format!(" · ≈{after} after").into(), Muted));
        }
        row.fragments.push(PiFragment::Line(title));
        if open {
            if self.summary.is_empty() {
                row.line("No summary text reported.", Muted);
            }
            if self.truncated {
                row.line("Summary clipped by Den.", Muted);
            }
            row.fragments.push(PiFragment::Markdown(&self.summary));
        }
        row
    }
}

fn markdown(text: &str) -> PiSection<'_> {
    PiSection {
        fragments: vec![PiFragment::Markdown(text)],
        ..PiSection::default()
    }
}

fn error_row<'a>(
    key: u64,
    native_id: Option<Arc<str>>,
    label: &'static str,
    text: &'a str,
) -> PiSection<'a> {
    let mut row = PiSection {
        block: Some(PiBlock::Error(key)),
        entries: vec![(key, PiEntryKind::Error, native_id)],
        ..PiSection::default()
    };
    row.line(label, PiTone::Trouble);
    if !text.is_empty() {
        row.fragments
            .push(PiFragment::Literal(text.into(), None, PiTone::Plain));
    }
    row
}
