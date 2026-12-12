//! Aggregate binding counts, transient notification history and read-only reports.
use super::{Input, Workspace};
use crate::editing::usage::{inventory, key_name};
use std::collections::{BTreeMap, VecDeque};
use unicode_segmentation::UnicodeSegmentation;

const MAX_MESSAGES: usize = 64;
const MESSAGE_BYTES: usize = 1024;

pub type UsageCounts = BTreeMap<String, u64>;

#[derive(Default)]
pub(super) struct Usage {
    baseline: UsageCounts,
    delta: UsageCounts,
    report: Option<Report>,
    health_id: u64,
    messages: VecDeque<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReportKind {
    Usage,
    Health(u64),
    Messages,
    Explorer,
}

struct Report {
    kind: ReportKind,
    rows: Vec<String>,
    offset: usize,
    used_start: usize,
    wrapping: Option<WrappedReport>,
}

struct WrappedReport {
    source: Vec<String>,
    width: usize,
}

impl Report {
    fn wrapped(kind: ReportKind, source: Vec<String>) -> Self {
        Self {
            kind,
            rows: Vec::new(),
            offset: 0,
            used_start: 0,
            wrapping: Some(WrappedReport { source, width: 0 }),
        }
    }
}

impl Usage {
    pub(super) fn remember_feedback(&mut self, message: &str) {
        let mut entry = String::new();
        for c in message.chars() {
            if entry.len() + c.len_utf8() > MESSAGE_BYTES {
                entry.push('…');
                break;
            }
            entry.push(if c.is_control() { ' ' } else { c });
        }
        let messages = &mut self.messages;
        if messages.front() != Some(&entry) {
            messages.push_front(entry);
            messages.truncate(MAX_MESSAGES);
        }
    }
}

impl Workspace {
    pub fn set_usage_baseline(&mut self, counts: UsageCounts) {
        self.usage.baseline = counts.into_iter().filter(|(id, _)| available(id)).collect();
    }

    pub fn take_usage_delta(&mut self) -> UsageCounts {
        std::mem::take(&mut self.usage.delta)
    }

    pub fn usage_report(&self) -> Option<(&[String], usize)> {
        let report = self
            .usage
            .report
            .as_ref()
            .filter(|report| report.kind == ReportKind::Usage)?;
        Some((&report.rows, report.offset))
    }

    pub(crate) fn active_report(&self) -> Option<(&'static str, &[String], usize)> {
        let report = self.usage.report.as_ref()?;
        let label = match report.kind {
            ReportKind::Usage => "USAGE",
            ReportKind::Health(_) => "HEALTH",
            ReportKind::Messages => "MESSAGES",
            ReportKind::Explorer => "EXPLORER APPLY",
        };
        Some((label, &report.rows, report.offset))
    }

    pub(super) fn show_explorer_result(&mut self, rows: Vec<String>) {
        self.usage.report = Some(Report {
            kind: ReportKind::Explorer,
            rows,
            offset: 0,
            used_start: 0,
            wrapping: None,
        });
    }

    /// Drain feedback for presentation. Coaching and LSP progress are separate
    /// from command feedback and never enter this session history.
    pub fn take_feedback(&mut self) -> String {
        let message = std::mem::take(&mut self.message);
        if !message.is_empty()
            && self.prompt_limit.is_none()
            && self.search_prompt_feedback().is_none()
        {
            self.usage.remember_feedback(&message);
        }
        message
    }

    pub(super) fn show_messages(&mut self) {
        let mut rows: Vec<_> = self.usage.messages.iter().cloned().collect();
        if rows.is_empty() {
            rows.push("No messages yet".into());
        }
        self.usage.report = Some(Report::wrapped(ReportKind::Messages, rows));
        self.layout_report(80);
    }

    // Wrap at display-cell boundaries so a long error or fallback is reachable.
    pub(crate) fn layout_report(&mut self, width: usize) {
        let Some(report) = &mut self.usage.report else {
            return;
        };
        let Some(wrapping) = &mut report.wrapping else {
            return;
        };
        if width == wrapping.width || width == 0 {
            return;
        }
        wrapping.width = width;
        report.rows.clear();
        report.offset = 0;
        for message in &wrapping.source {
            let mut line = String::new();
            let mut cells = 0;
            for part in message.graphemes(true) {
                let size = crate::editing::columns::cell_width(part, cells);
                if cells > 0 && cells + size > width {
                    report.rows.push(std::mem::take(&mut line));
                    cells = 0;
                }
                line.push_str(part);
                cells += size;
            }
            report.rows.push(line);
        }
    }

    pub(super) fn show_health(&mut self, tool: Option<String>) -> Option<super::Effect> {
        self.usage.health_id = self.usage.health_id.wrapping_add(1);
        let id = self.usage.health_id;
        self.usage.report = Some(Report::wrapped(
            ReportKind::Health(id),
            vec!["Checking external tools…".into()],
        ));
        Some(super::Effect::ToolHealth { id, tool })
    }

    pub fn finish_health(&mut self, id: u64, rows: Vec<String>) {
        if let Some(report) = &mut self.usage.report
            && report.kind == ReportKind::Health(id)
        {
            *report = Report::wrapped(ReportKind::Health(id), rows);
        }
    }

    pub(super) fn record_usage(&mut self, id: String) {
        if available(&id) {
            let count = self.usage.delta.entry(id).or_default();
            *count = count.saturating_add(1);
        }
    }

    pub(super) fn record_usage_key(&mut self, context: &str, input: &Input) {
        if let Some(key) = key_name(input) {
            self.record_usage(format!("{context} {key}"));
        }
    }

    pub(super) fn absorb_usage(&mut self, counts: UsageCounts) {
        for (id, amount) in counts {
            let count = self.usage.delta.entry(id).or_default();
            *count = count.saturating_add(amount);
        }
    }

    pub(super) fn show_usage(&mut self) {
        let mut unused = Vec::new();
        let mut used = Vec::new();
        for id in inventory()
            .iter()
            .map(String::as_str)
            .chain(UI_KEYS.iter().copied())
        {
            let count = self
                .usage
                .baseline
                .get(id)
                .copied()
                .unwrap_or(0)
                .saturating_add(self.usage.delta.get(id).copied().unwrap_or(0));
            if count == 0 {
                unused.push(id);
            } else {
                used.push((count, id));
            }
        }
        unused.sort_unstable();
        used.sort_unstable_by(|(a, left), (b, right)| b.cmp(a).then_with(|| left.cmp(right)));
        let mut rows = vec![format!("Never used ({})", unused.len())];
        rows.extend(unused.into_iter().map(|id| format!("     0  {id}")));
        rows.push(String::new());
        let used_start = rows.len();
        rows.push(format!("Used ({})", used.len()));
        rows.extend(
            used.into_iter()
                .map(|(count, id)| format!("{count:>6}  {id}")),
        );
        self.usage.report = Some(Report {
            kind: ReportKind::Usage,
            rows,
            offset: 0,
            used_start,
            wrapping: None,
        });
    }

    pub(super) fn handle_report(&mut self, input: Input) {
        if self.usage_report().is_some() {
            self.record_usage_key("Usage", &input);
        }
        let page = self.workspace_body_height().max(1);
        let Some(Report {
            kind,
            rows,
            offset,
            used_start,
            ..
        }) = &mut self.usage.report
        else {
            return;
        };
        let last = rows.len().saturating_sub(page);
        *offset = (*offset).min(last);
        match input {
            Input::Escape | Input::Control('c') | Input::Char('q') => self.usage.report = None,
            Input::Char('j') | Input::Down => *offset = (*offset + 1).min(last),
            Input::Char('k') | Input::Up => *offset = offset.saturating_sub(1),
            Input::Control('d') => *offset = (*offset + page.div_ceil(2)).min(last),
            Input::Control('u') => *offset = offset.saturating_sub(page.div_ceil(2)),
            Input::Home | Input::Char('g') => *offset = 0,
            Input::End | Input::Char('G') => *offset = last,
            Input::Char('u') if *kind == ReportKind::Usage => *offset = (*used_start).min(last),
            _ => {}
        }
    }
}

fn available(id: &str) -> bool {
    inventory().contains(id) || UI_KEYS.contains(&id)
}

const UI_KEYS: &[&str] = &[
    "Completion open <C-Space>",
    "Completion docs <C-Space>",
    "Completion accept <Tab>",
    "Import accept <Tab>",
    "Path accept <Tab>",
    "Call accept <Tab>",
    "Call next argument <Tab>",
    "Call exit <Tab>",
    "History <Esc>",
    "History <C-c>",
    "History q",
    "History j",
    "History k",
    "History <Up>",
    "History <Down>",
    "History <Home>",
    "History <End>",
    "History <Enter>",
    "Picker <C-t>",
    "Picker <C-r>",
    "Picker <Up>",
    "Picker <Down>",
    "Picker <C-j>",
    "Picker <C-k>",
    "Picker <Enter>",
    "Picker <C-s>",
    "Picker <C-v>",
    "Picker <Esc>",
    "Picker <C-c>",
    "Bookmark dd",
    "Bookmark J",
    "Bookmark K",
    "Prompt <Enter>",
    "Prompt <Up>",
    "Prompt <Down>",
    "Prompt <Tab>",
    "Prompt <Esc>",
    "Prompt <C-c>",
    "Usage <Esc>",
    "Usage <C-c>",
    "Usage q",
    "Usage j",
    "Usage k",
    "Usage <Up>",
    "Usage <Down>",
    "Usage <C-d>",
    "Usage <C-u>",
    "Usage <Home>",
    "Usage <End>",
    "Usage g",
    "Usage G",
    "Usage u",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Document;

    #[test]
    fn messages_are_bounded_deduplicated_and_reflow_without_splitting_graphemes() {
        let mut w = Workspace::new(Document::from_text(""));
        for n in 0..MAX_MESSAGES + 1 {
            w.message = n.to_string();
            w.take_feedback();
        }
        for _ in 0..2 {
            w.message = "e\u{301}界\ncontrol".into();
            w.take_feedback();
        }
        w.show_messages();
        let (_, rows, _) = w.active_report().unwrap();
        assert_eq!(rows.len(), MAX_MESSAGES);
        assert_eq!(rows[0], "e\u{301}界 control");
        assert_eq!(rows[1], MAX_MESSAGES.to_string());
        assert_eq!(rows.last().unwrap(), "2");
        w.layout_report(2);
        let (_, rows, _) = w.active_report().unwrap();
        assert_eq!(&rows[..2], ["e\u{301}", "界"]);
        w.message = "🦦".repeat(MESSAGE_BYTES);
        w.take_feedback();
        assert!(w.usage.messages[0].ends_with('…'));
        assert!(w.usage.messages[0].len() <= MESSAGE_BYTES + '…'.len_utf8());
    }
}
