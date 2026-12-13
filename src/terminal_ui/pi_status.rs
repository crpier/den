//! Pi status has a guaranteed context slot; other fields compete only for spare cells.
use super::{Span, Style, Theme, ThemeColor, Workspace, buffer_row, display_width, pi, safe_text};

const GAP: &str = " · ";
const GAP_WIDTH: usize = 3;

pub(super) struct ContextLabel {
    bare: String,
    compact: String,
    full: String,
}

impl ContextLabel {
    pub(super) fn new(workspace: &Workspace) -> Option<Self> {
        if !workspace.is_pi_tab() {
            return None;
        }
        let stats = workspace.pi_session_stats();
        let context = stats.and_then(|stats| stats.context);
        let mark = if workspace.pi_context_estimated() {
            "~"
        } else {
            ""
        };
        let bare = match context {
            Some((Some(used), window)) if window > 0 => {
                let percent = u128::from(used) * 100 / u128::from(window);
                if percent == 0 && used > 0 {
                    format!("{mark}<1%")
                } else {
                    format!("{mark}{percent}%")
                }
            }
            _ => "?".into(),
        };
        let compact = format!("ctx {bare}");
        let full = context.map_or_else(
            || compact.clone(),
            |(used, window)| {
                let used = used.map_or_else(|| "?".into(), token_count);
                format!("ctx {mark}{used}/{}", token_count(window))
            },
        );
        Some(Self {
            bare,
            compact,
            full,
        })
    }

    pub(super) fn minimum_width(&self) -> usize {
        self.bare.len()
    }

    fn compact(&self, width: usize) -> &str {
        if self.compact.len() <= width {
            &self.compact
        } else {
            &self.bare
        }
    }

    fn best(&self, width: usize) -> &str {
        if self.full.len() <= width {
            &self.full
        } else {
            self.compact(width)
        }
    }

    pub(super) fn append_to_status(
        &self,
        workspace: &Workspace,
        status: String,
        width: usize,
        theme: &Theme,
    ) -> Vec<Span<'static>> {
        let label = self.best(width.saturating_sub(display_width(&status, 0) + GAP_WIDTH));
        let room = width.saturating_sub(label.len() + GAP_WIDTH);
        let keep_status = room > 0;
        let label = if keep_status { label } else { self.best(width) };
        let mut spans = Vec::new();
        if keep_status {
            // Preserve the front of editable-buffer status (mode and opening hints).
            use unicode_segmentation::UnicodeSegmentation;
            let mut used = 0;
            let prefix: String = status
                .graphemes(true)
                .take_while(|part| {
                    used += display_width(part, used);
                    used <= room
                })
                .collect();
            spans.extend([Span::raw(prefix), accent(GAP, theme.overlay_muted)]);
        }
        spans.push(accent(label.to_owned(), theme.syntax.enum_member));
        let remaining = width.saturating_sub(spans.iter().map(Span::width).sum());
        spans.extend(pi::status_details(workspace, remaining, theme));
        spans
    }
}

pub(super) fn pi_status_label(
    workspace: &Workspace,
    context: &ContextLabel,
    width: usize,
    mode: &str,
    modified: &str,
    draft: bool,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mode = format!(" {mode}  ");
    let mode_width = display_width(&mode, 0);
    // On the smallest terminals, context outranks the mode and buffer identity.
    let show_mode = width >= mode_width + context.minimum_width();
    let mut budget = width.saturating_sub(if show_mode { mode_width } else { 0 });
    let mut label = context.compact(budget);
    budget = budget.saturating_sub(label.len());

    let activity = workspace.pi_activity();
    // Keep room for the first (blocking) status entry before optional session metadata.
    let question_room = if activity.waiting_for_answer() {
        workspace
            .pi_status_entries()
            .next()
            .map_or(0, |(_, entry)| {
                budget.min(GAP_WIDTH + display_width(entry, 0))
            })
    } else {
        0
    };
    let mut fields = Fields {
        budget: budget - question_room,
        muted: theme.overlay_muted,
        spans: Vec::new(),
    };
    if workspace.pi_history_waiting_here() {
        for hint in [
            "Reading saved Pi history… · Esc cancels",
            "History · Esc cancels",
            "Esc cancels",
            "Esc",
        ] {
            if fields.push(hint, theme.progress_task) {
                break;
            }
        }
    }
    if let Some(room) = workspace.draft_capacity().filter(|&room| room <= 1024) {
        fields.push(format!("{room} B left"), theme.syntax.literal);
    }
    if let Some(activity) = activity.status_label(draft) {
        fields.push(activity, theme.progress_task);
    }
    if let Some(pending) = workspace.pi_pending_label() {
        fields.push(pending, theme.progress_task);
    }
    if draft {
        let hint = workspace.pi_draft_hint();
        if !fields.push(hint, theme.status_foreground)
            && let Some((send, _)) = hint.split_once(GAP)
        {
            fields.push(send, theme.status_foreground);
        }
    }
    let controls = std::mem::take(&mut fields.spans);
    let model = workspace.pi_model();
    let model_id = model.map(|model| safe_text(model.id()));
    let model_room = model_id
        .as_ref()
        .map_or(0, |id| (GAP_WIDTH + display_width(id, 0)).min(24));
    let extra_context = context.full.len().saturating_sub(label.len());
    if fields.budget >= extra_context + model_room {
        fields.budget -= extra_context;
        label = &context.full;
    }
    let draft_name = draft
        .then(|| workspace.item_label(workspace.active_document_id()))
        .flatten();
    let identity = if let Some(name) = draft_name
        .as_deref()
        .into_iter()
        .chain(["Pi"])
        .find(|name| fields.budget >= GAP_WIDTH + name.len() + modified.len() + model_room)
    {
        fields.budget -= GAP_WIDTH + name.len() + modified.len();
        format!("{name}{modified}")
    } else if !modified.is_empty() && fields.budget >= GAP_WIDTH + modified.trim_start().len() {
        fields.budget -= GAP_WIDTH + modified.trim_start().len();
        modified.trim_start().to_owned()
    } else {
        String::new()
    };
    if let (Some(model), Some(id)) = (model, model_id) {
        if !fields.push(safe_text(&model.label()), theme.overlay_border)
            && !fields.push(id.as_str(), theme.overlay_border)
            && fields.budget >= GAP_WIDTH + 8
        {
            fields.push(
                buffer_row::identity_suffix(&id, fields.budget - GAP_WIDTH),
                theme.overlay_border,
            );
        }
    } else {
        fields.push("model unavailable", theme.overlay_muted);
    }
    if let Some(thinking) = workspace.pi_thinking() {
        fields.push(
            format!("thinking {}", safe_text(thinking)),
            theme.syntax.keyword,
        );
    }
    fields.spans.extend(controls);
    fields.budget += question_room;
    fields.append_pi_details(workspace, theme);
    if let Some(name) = workspace.pi_session_name() {
        fields.push(safe_text(name), theme.syntax.r#type);
    }
    if let Some(stats) = workspace.pi_session_stats() {
        let usage = [
            ("↑", stats.input),
            ("↓", stats.output),
            ("R", stats.cache_read),
            ("W", stats.cache_write),
        ]
        .into_iter()
        .filter_map(|(mark, tokens)| {
            tokens
                .filter(|&n| n > 0)
                .map(|n| format!("{mark}{}", token_count(n)))
        })
        .collect::<Vec<_>>()
        .join(" ");
        fields.push(usage, theme.overlay_muted);
        if let Some(cost) = stats.cost {
            fields.push(format!("${cost:.3}"), theme.overlay_muted);
        }
    }
    fields.push("Space Space S info", theme.overlay_muted);

    let mut spans = Vec::with_capacity(fields.spans.len() + 4);
    if show_mode {
        spans.push(Span::raw(mode));
    }
    if !identity.is_empty() {
        spans.extend([Span::raw(identity), accent(GAP, theme.overlay_muted)]);
    }
    spans.push(accent(label.to_owned(), theme.syntax.enum_member));
    spans.extend(fields.spans);
    spans
}

fn accent(text: impl Into<String>, color: ThemeColor) -> Span<'static> {
    Span::styled(text.into(), Style::default().fg(color.into()))
}

struct Fields {
    budget: usize,
    muted: ThemeColor,
    spans: Vec<Span<'static>>,
}

impl Fields {
    fn push(&mut self, field: impl Into<String>, color: ThemeColor) -> bool {
        let field = field.into();
        let width = display_width(&field, 0);
        if width == 0 || width + GAP_WIDTH > self.budget {
            return false;
        }
        self.budget -= width + GAP_WIDTH;
        self.spans
            .extend([accent(GAP, self.muted), accent(field, color)]);
        true
    }

    fn append_pi_details(&mut self, workspace: &Workspace, theme: &Theme) {
        let details = pi::status_details(workspace, self.budget, theme);
        self.budget = self
            .budget
            .saturating_sub(details.iter().map(Span::width).sum());
        self.spans.extend(details);
    }
}

fn token_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1000..=9999 => format!("{:.1}k", count as f64 / 1000.0),
        10_000..=999_999 => format!("{:.0}k", count as f64 / 1000.0),
        1_000_000..=9_999_999 => format!("{:.1}M", count as f64 / 1_000_000.0),
        _ => format!("{:.0}M", count as f64 / 1_000_000.0),
    }
}
