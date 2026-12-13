//! A session snapshot in a regular read-only buffer, not a Pi prompt or RPC action.
use super::{Document, State, Workspace, delivery::PiQueueKind};
use crate::document::{generated_text::GeneratedText, rendered_markdown::PiTone};

const LABEL: &str = "Pi session info";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PiActivity {
    Disconnected,
    Starting,
    Switching,
    Closing,
    Question,
    Compacting,
    Sending,
    Working,
    Idle,
}

impl PiActivity {
    fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Starting => "Starting",
            Self::Switching => "Switching",
            Self::Closing => "Closing",
            Self::Question => "Waiting for answer",
            Self::Compacting => "Compacting",
            Self::Sending => "Sending",
            Self::Working => "Working",
            Self::Idle => "Idle",
        }
    }

    pub(crate) fn waiting_for_answer(self) -> bool {
        self == Self::Question
    }

    pub(crate) fn status_label(self, draft: bool) -> Option<&'static str> {
        match self {
            // Questions already have an actionable extension-status hint.
            Self::Question | Self::Idle => None,
            // The draft's own hint describes these states.
            Self::Starting | Self::Disconnected if draft => None,
            _ => Some(self.label()),
        }
    }
}

#[derive(Default)]
struct Pending {
    steers: usize,
    pi_follow_ups: usize,
    den_follow_ups: usize,
    compact: bool,
    recovery: usize,
    drafts: usize,
}

impl Workspace {
    pub(super) fn show_pi_session_info(&mut self) {
        if self.pi.state == State::Disconnected {
            self.message = "Attach a Pi session to read its information".into();
            return;
        }
        let existing = self
            .pi
            .session_info
            .filter(|&id| self.document_by_id(id).is_some());
        let info_pane = existing.and_then(|id| {
            self.pi.tab.filter(|&tab| self.focus_tab(tab))?;
            self.pi_reader_pane()
                .filter(|&pane| self.pane_document_id(pane) == Some(id))
        });
        if let Some(pane) = info_pane {
            self.leave_quickfix_window();
            self.focus_pane(pane);
        } else if !self.show_pi_transcript() {
            return;
        }
        let report = Document::from_generated_text(LABEL, self.pi_session_info_text());
        let id = if let Some(id) = existing {
            self.replace_reader(id, report);
            id
        } else {
            self.register_open_document(report, false).0
        };
        self.pi.session_info = Some(id);
        self.switch_window_buffer(id);
        self.prepare_active_viewport();
    }

    pub(crate) fn pi_activity(&self) -> PiActivity {
        match self.pi.state {
            State::Disconnected => PiActivity::Disconnected,
            State::Starting => PiActivity::Starting,
            State::Switching => PiActivity::Switching,
            State::Closing => PiActivity::Closing,
            _ if self.pi.interaction.waiting() => PiActivity::Question,
            _ if self.pi.delivery.compact_active.is_some() => PiActivity::Compacting,
            _ if self.pi.delivery.has_in_flight() => PiActivity::Sending,
            State::Running => PiActivity::Working,
            State::Idle => PiActivity::Idle,
        }
    }

    pub(crate) fn pi_pending_label(&self) -> Option<String> {
        let pending = self.pi_pending();
        let queued = pending.steers + pending.pi_follow_ups + pending.den_follow_ups;
        if self.pi.state == State::Idle
            && queued == 0
            && self
                .pi
                .delivery
                .compact
                .as_ref()
                .is_some_and(|row| self.pi.delivery.compact_probe == Some(row.id))
        {
            return Some("Checking compaction…".into());
        }
        match (queued, pending.compact) {
            (0, false) => None,
            (0, true) => Some("Compact queued".into()),
            (n, false) => Some(format!("{n} queued")),
            (n, true) => Some(format!("{n} queued + compact")),
        }
    }

    fn pi_pending(&self) -> Pending {
        let mut pending = Pending {
            compact: self.pi.delivery.compact.is_some(),
            ..Pending::default()
        };
        for row in self.pi_queue_rows() {
            match row.kind {
                PiQueueKind::Steer => pending.steers += 1,
                PiQueueKind::RemoteFollowUp => pending.pi_follow_ups += 1,
                PiQueueKind::FollowUp => pending.den_follow_ups += 1,
                PiQueueKind::Recovery => pending.recovery += 1,
                PiQueueKind::UnsentDraft => pending.drafts += 1,
                PiQueueKind::Compact => {}
            }
        }
        pending
    }

    fn pi_session_info_text(&self) -> GeneratedText {
        use PiTone::*;
        let mut text = GeneratedText::default();
        text.push(LABEL, Tool);
        text.line(" (snapshot)", Muted);
        text.line("", Plain);
        let stats = self.pi_session_stats();
        let name = self.pi_session_name().unwrap_or("Unnamed");
        let id = self.pi.session_id.as_deref().unwrap_or("Unknown");
        let file = self
            .pi
            .session_file
            .as_ref()
            .map(|file| file.to_string_lossy());
        let directory = self
            .pi
            .directory
            .as_deref()
            .map(|cwd| cwd.to_string_lossy());
        let model = self.pi_model().map(|model| model.label());
        let context = stats.and_then(|stats| stats.context).map(|(used, window)| {
            let used = match used {
                Some(n) if stats.is_some_and(|stats| stats.context_estimated) => {
                    format!("~{n} (estimated)")
                }
                Some(n) => n.to_string(),
                None => "Unknown".into(),
            };
            format!("{used} / {window} tokens")
        });
        let activity = self.pi_activity();
        let activity_tone = match activity {
            PiActivity::Idle => Success,
            PiActivity::Disconnected => Trouble,
            PiActivity::Compacting => Compaction,
            _ => Live,
        };
        let context_tone = if stats.is_some_and(|stats| {
            stats.context_estimated && stats.context.is_some_and(|(used, _)| used.is_some())
        }) {
            Notice
        } else {
            Plain
        };
        for (label, value, tone) in [
            ("Name", name, Plain),
            ("ID", id, Plain),
            (
                "Session file",
                file.as_deref().unwrap_or("Not reported"),
                Plain,
            ),
            (
                "Working directory",
                directory.as_deref().unwrap_or("Unverified"),
                Plain,
            ),
            ("Model", model.as_deref().unwrap_or("Unavailable"), Plain),
            (
                "Thinking effort",
                self.pi_thinking().unwrap_or("Unavailable"),
                Plain,
            ),
            (
                "Context",
                context.as_deref().unwrap_or("Unknown"),
                context_tone,
            ),
            ("State", activity.label(), activity_tone),
        ] {
            field(&mut text, label, value, tone);
        }
        text.line("", Plain);
        text.line("Session usage", Tool);
        for (label, count) in [
            ("Input tokens", stats.and_then(|stats| stats.input)),
            ("Output tokens", stats.and_then(|stats| stats.output)),
            (
                "Cache read tokens",
                stats.and_then(|stats| stats.cache_read),
            ),
            (
                "Cache write tokens",
                stats.and_then(|stats| stats.cache_write),
            ),
            ("Total tokens", stats.and_then(|stats| stats.total)),
        ] {
            let count = count.map_or_else(|| "Unknown".into(), |count| count.to_string());
            field(&mut text, label, &count, Plain);
        }
        let cost = stats
            .and_then(|stats| stats.cost)
            .map_or_else(|| "Unknown".into(), |cost| format!("${cost:.6}"));
        field(&mut text, "Estimated cost (USD)", &cost, Plain);
        text.line("", Plain);
        text.line("Pending work", Tool);
        let pending = self.pi_pending();
        for (label, count) in [
            ("Steers (Pi)", pending.steers),
            ("Follow-ups (Pi)", pending.pi_follow_ups),
            ("Follow-ups (Den)", pending.den_follow_ups),
            ("Recoverable, not queued (Den)", pending.recovery),
            ("Inactive unsent drafts (Den)", pending.drafts),
        ] {
            field(&mut text, label, &count.to_string(), Plain);
        }
        for (label, value) in [
            ("Sending", self.pi.delivery.has_in_flight()),
            ("Compaction queued", pending.compact),
            ("Question awaiting answer", self.pi.interaction.waiting()),
            ("Unsent draft", self.has_pi_draft()),
        ] {
            let (value, tone) = if value { ("yes", Live) } else { ("no", Plain) };
            field(&mut text, label, value, tone);
        }
        text.line("", Plain);
        text.line(
            "Ctrl-6: alternate buffer · Space Space S: refresh snapshot",
            Muted,
        );
        text
    }
}

fn field(text: &mut GeneratedText, label: &str, value: &str, tone: PiTone) {
    // Names and paths cannot introduce report rows or terminal controls.
    let value: String = value
        .chars()
        .map(|c| if c.is_control() { '�' } else { c })
        .collect();
    text.push(label, PiTone::Field);
    text.push(": ", PiTone::Plain);
    text.line(&value, tone);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::Input,
        workspace::{PiEvent, PiModel, PiRequest, PiSessionStats, PiUpdate},
    };

    fn keys(w: &mut Workspace, sequence: &str) {
        for key in sequence.chars() {
            assert!(w.handle(Input::Char(key)).is_none());
        }
    }

    #[test]
    fn pi_session_info_uses_the_pi_cwd_and_ordinary_read_only_navigation() {
        let pi_checkout = tempfile::tempdir().unwrap();
        let pinned = tempfile::tempdir().unwrap();
        let mut w = Workspace::new(Document::from_text("source"));
        w.layout_panes(90, 24);
        let source_tab = w.active_tab_id();
        let Some(PiRequest::Open { generation, .. }) =
            w.start_pi(pi_checkout.path().to_owned(), None, true)
        else {
            panic!("expected a Pi session request");
        };
        let transcript = w.pi.transcript.unwrap();
        for event in [
            PiEvent::Busy,
            PiEvent::Queue {
                steering: vec!["Pi steer".into()],
                follow_up: vec!["Pi follow-up".into()],
            },
            PiEvent::SessionInfo {
                id: Some("fixture-id".into()),
                name: Some("Fixture chat".into()),
                thinking: Some("high".into()),
            },
            PiEvent::SessionFile(pi_checkout.path().join("session.jsonl")),
            PiEvent::Model(PiModel::parse(
                &serde_json::json!({"provider":"fixture", "id":"atlas-vision"}),
            )),
            PiEvent::SessionStats(Some(PiSessionStats {
                context: Some((Some(12_000), 200_000)),
                context_estimated: true,
                input: Some(12),
                output: Some(14),
                cache_read: Some(1_000),
                cache_write: Some(2),
                total: Some(1_028),
                cost: Some(0.012),
            })),
        ] {
            w.finish_pi(PiUpdate { generation, event });
        }
        assert!(w.handle(Input::Enter).is_none());
        assert!(w.handle(Input::Paste("Den follow-up".into())).is_none());
        assert!(w.handle(Input::Control('y')).is_none());
        assert!(w.schedule_pi_compaction(String::new()).is_none());
        assert!(w.focus_tab(source_tab));
        w.set_project_root(Some(pinned.path().to_owned()));
        keys(&mut w, "  S");
        assert!(w.is_pi_tab());
        assert_eq!(w.document.generated_label(), Some(LABEL));
        let id = w.active_document_id();
        let text = w.document.snapshot().to_string();
        assert!(text.contains(&format!(
            "Working directory: {}",
            pi_checkout.path().display()
        )));
        assert!(text.contains(&format!(
            "Session file: {}",
            pi_checkout.path().join("session.jsonl").display()
        )));
        assert!(!text.contains(&pinned.path().display().to_string()));
        for field in [
            "Name: Fixture chat",
            "ID: fixture-id",
            "Model: fixture/atlas-vision",
            "Thinking effort: high",
            "Context: ~12000 (estimated) / 200000 tokens",
            "State: Working",
            "Input tokens: 12",
            "Output tokens: 14",
            "Cache read tokens: 1000",
            "Cache write tokens: 2",
            "Total tokens: 1028",
            "Estimated cost (USD): $0.012000",
            "Steers (Pi): 1",
            "Follow-ups (Pi): 1",
            "Follow-ups (Den): 1",
            "Compaction queued: yes",
        ] {
            assert!(
                text.lines().any(|line| line == field),
                "missing {field}: {text}"
            );
        }
        for (span, tone) in [
            ("Pi session info", PiTone::Tool),
            ("(snapshot)", PiTone::Muted),
            ("Working directory", PiTone::Field),
            ("Fixture chat", PiTone::Plain),
            ("~12000", PiTone::Notice),
            ("Working\n", PiTone::Live),
            ("Session usage", PiTone::Tool),
            ("Pending work", PiTone::Tool),
        ] {
            assert_eq!(
                w.document.pi_tone_at(text.find(span).unwrap()),
                tone,
                "{span}"
            );
        }
        keys(&mut w, "jj");
        assert_eq!(w.cursor_line(), 2);
        keys(&mut w, "yy");
        assert_eq!(
            w.registers.get(None).unwrap().text().trim_end(),
            "Name: Fixture chat"
        );
        keys(&mut w, "ix");
        assert_eq!(w.document.snapshot().to_string(), text);

        assert!(w.handle(Input::Control('6')).is_none());
        assert_eq!(w.active_document_id(), id, "rejected insert owns input");
        assert!(w.handle(Input::Escape).is_none());
        assert!(w.handle(Input::Control('6')).is_none());
        assert_eq!(w.active_document_id(), transcript);
        assert_eq!(w.item_label(id).as_deref(), Some(LABEL));
        assert_ne!(w.item_label(transcript).as_deref(), Some(LABEL));
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SessionStats(None),
        });
        keys(&mut w, "  S");
        assert_eq!(w.active_document_id(), id);
        assert!(
            w.document
                .snapshot()
                .to_string()
                .contains("Context: Unknown")
        );
    }
}
