//! Aggregate binding counts and the read-only usage report.
use super::{Input, Workspace};
use crate::editing::usage::{inventory, key_name};
use std::collections::BTreeMap;

pub type UsageCounts = BTreeMap<String, u64>;

#[derive(Default)]
pub(super) struct Usage {
    baseline: UsageCounts,
    delta: UsageCounts,
    report: Option<Report>,
    health_id: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReportKind {
    Usage,
    Health(u64),
    Explorer,
}

struct Report {
    kind: ReportKind,
    rows: Vec<String>,
    offset: usize,
    used_start: usize,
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
        });
    }

    pub(super) fn show_health(&mut self) -> Option<super::Effect> {
        self.usage.health_id = self.usage.health_id.wrapping_add(1);
        let id = self.usage.health_id;
        self.usage.report = Some(Report {
            kind: ReportKind::Health(id),
            rows: vec!["Checking external tools…".into()],
            offset: 0,
            used_start: 0,
        });
        Some(super::Effect::ToolHealth(id))
    }

    pub fn finish_health(&mut self, id: u64, rows: Vec<String>) {
        if let Some(report) = &mut self.usage.report
            && report.kind == ReportKind::Health(id)
        {
            report.rows = rows;
            report.offset = 0;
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
