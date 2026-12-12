//! Pi's extension UI subprotocol. Dialog IDs are opaque and live only in the RPC worker.
use super::{PiEvent, brief};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

#[cfg(test)]
mod tests;

pub(in crate::workspace) const MAX_ANSWER_BYTES: usize = 64 * 1024;
const MAX_CHOICES: usize = 1024;
const MAX_CHOICES_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiNoticeLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug)]
pub struct PiQuestion {
    pub sequence: u64,
    pub title: String,
    pub kind: PiQuestionKind,
}

#[derive(Debug)]
pub enum PiQuestionKind {
    Select(Vec<String>),
    Confirm { message: String },
    Input { placeholder: String },
    Editor { prefill: String },
}

#[derive(Debug, PartialEq, Eq)]
pub enum PiAnswer {
    Choice(usize),
    Confirmed(bool),
    Text(String),
    Cancelled,
}

pub struct PiReply {
    pub generation: u64,
    pub sequence: u64,
    pub answer: PiAnswer,
}

#[derive(Default)]
pub(super) struct Dialog {
    next: u64,
    pending: Option<Pending>,
}

struct Pending {
    id: String,
    sequence: u64,
    deadline: Option<Instant>,
    answer: AnswerKind,
}

enum AnswerKind {
    Select(Vec<String>),
    Confirm,
    Input,
    Editor,
}

pub(super) enum ExtensionEvent {
    Feedback(PiEvent),
    Ask {
        id: String,
        kind: PiQuestionKind,
        title: String,
        deadline: Option<Instant>,
    },
    Reject {
        id: String,
        reason: &'static str,
    },
}

impl ExtensionEvent {
    pub(super) fn parse(record: &Value, now: Instant) -> Option<Self> {
        let method = record["method"].as_str()?;
        let field = |key| record[key].as_str().unwrap_or_default();
        let event = match method {
            "notify" => Self::Feedback(PiEvent::Feedback {
                level: match field("notifyType") {
                    "warning" => PiNoticeLevel::Warning,
                    "error" => PiNoticeLevel::Error,
                    _ => PiNoticeLevel::Info,
                },
                message: brief(record["message"].as_str()?),
            }),
            "setStatus" => Self::Feedback(PiEvent::ExtensionStatus {
                // The key is an identity, not display text; don't clip it or alias distinct keys.
                key: record["statusKey"]
                    .as_str()
                    .filter(|key| key.len() <= 1024)?
                    .to_owned(),
                text: record["statusText"]
                    .as_str()
                    .map(brief)
                    .filter(|text| !text.trim().is_empty()),
            }),
            "select" | "confirm" | "input" | "editor" => {
                let id = record["id"].as_str()?.to_owned();
                let kind = match method {
                    "select" => match choices(&record["options"]) {
                        Some(choices) => PiQuestionKind::Select(choices),
                        None => {
                            return Some(Self::Reject {
                                id,
                                reason: "Pi choices are empty or exceed Den’s limit",
                            });
                        }
                    },
                    "confirm" => PiQuestionKind::Confirm {
                        message: brief(field("message")),
                    },
                    "input" => PiQuestionKind::Input {
                        placeholder: brief(field("placeholder")),
                    },
                    _ if field("prefill").len() <= MAX_ANSWER_BYTES => PiQuestionKind::Editor {
                        prefill: field("prefill").to_owned(),
                    },
                    _ => {
                        return Some(Self::Reject {
                            id,
                            reason: "Pi editor prefill exceeds Den’s limit",
                        });
                    }
                };
                let title = brief(field("title"));
                let title = if title.trim().is_empty() {
                    "Pi question".into()
                } else {
                    title
                };
                // Pi also expires its own request. Keep the two lifecycles independent:
                // a late local answer is discarded rather than fed to a different question.
                let deadline = record["timeout"]
                    .as_u64()
                    .and_then(|ms| now.checked_add(Duration::from_millis(ms)));
                Self::Ask {
                    id,
                    title,
                    kind,
                    deadline,
                }
            }
            _ => return None, // Widget/title/editor mutations are not part of Den's UI.
        };
        Some(event)
    }
}

fn choices(value: &Value) -> Option<Vec<String>> {
    let choices = value
        .as_array()
        .filter(|items| !items.is_empty() && items.len() <= MAX_CHOICES)?;
    let mut bytes = 0;
    choices
        .iter()
        .map(|value| {
            let text = value.as_str()?;
            bytes += text.len();
            (bytes <= MAX_CHOICES_BYTES).then(|| text.to_owned())
        })
        .collect()
}

impl Dialog {
    pub(super) fn active(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref()?.deadline
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        self.deadline().is_some_and(|deadline| deadline <= now)
    }

    pub(super) fn has_id(&self, id: &str) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.id == id)
    }

    pub(super) fn open(
        &mut self,
        id: String,
        title: String,
        kind: PiQuestionKind,
        deadline: Option<Instant>,
    ) -> PiQuestion {
        let sequence = self.next;
        self.next = self.next.wrapping_add(1);
        let answer = match &kind {
            PiQuestionKind::Select(choices) => AnswerKind::Select(choices.clone()),
            PiQuestionKind::Confirm { .. } => AnswerKind::Confirm,
            PiQuestionKind::Input { .. } => AnswerKind::Input,
            PiQuestionKind::Editor { .. } => AnswerKind::Editor,
        };
        self.pending = Some(Pending {
            id,
            sequence,
            deadline,
            answer,
        });
        PiQuestion {
            sequence,
            title,
            kind,
        }
    }

    pub(super) fn answer(&mut self, generation: u64, reply: PiReply) -> Option<(u64, Value)> {
        let pending = self.pending.as_ref()?;
        if reply.generation != generation || reply.sequence != pending.sequence {
            return None;
        }
        let mut response = json!({"type":"extension_ui_response", "id":pending.id});
        match (reply.answer, &pending.answer) {
            (PiAnswer::Cancelled, _) => response["cancelled"] = true.into(),
            (PiAnswer::Confirmed(confirmed), AnswerKind::Confirm) => {
                response["confirmed"] = confirmed.into()
            }
            (PiAnswer::Choice(index), AnswerKind::Select(options)) => {
                response["value"] = options.get(index)?.as_str().into()
            }
            (PiAnswer::Text(text), AnswerKind::Input)
                if text.len() <= MAX_ANSWER_BYTES && !text.contains(['\n', '\r']) =>
            {
                response["value"] = text.into()
            }
            (PiAnswer::Text(text), AnswerKind::Editor) if text.len() <= MAX_ANSWER_BYTES => {
                response["value"] = text.into()
            }
            _ => return None,
        }
        self.pending = None;
        Some((reply.sequence, response))
    }

    pub(super) fn cancel(&mut self) -> Option<(u64, Value)> {
        let pending = self.pending.take()?;
        Some((pending.sequence, cancelled(&pending.id)))
    }
}

pub(super) fn cancelled(id: &str) -> Value {
    json!({"type":"extension_ui_response", "id":id, "cancelled":true})
}

pub(super) fn retry(record: &Value) -> Option<PiEvent> {
    let number = |name| record[name].as_u64();
    let detail = |name| {
        record[name]
            .as_str()
            .map(brief)
            .filter(|text| !text.is_empty())
    };
    let (active, level, message) = match record["type"].as_str()? {
        "auto_retry_start" => {
            let activity = match (number("attempt"), number("maxAttempts")) {
                (Some(attempt), Some(max)) => format!("Retry {attempt}/{max}"),
                _ => "Retrying".into(),
            };
            let mut message = activity.clone();
            if let Some(delay) = number("delayMs") {
                message.push_str(&format!(
                    " in {:.1}s",
                    std::time::Duration::from_millis(delay).as_secs_f64()
                ));
            }
            if let Some(error) = detail("errorMessage") {
                message.push_str(": ");
                message.push_str(&error);
            }
            (Some(activity), PiNoticeLevel::Warning, message)
        }
        "auto_retry_end" if record["success"] == true => {
            (None, PiNoticeLevel::Info, "Retry succeeded".into())
        }
        "auto_retry_end" => (
            None,
            PiNoticeLevel::Error,
            detail("finalError").map_or_else(
                || "Retry failed".into(),
                |error| format!("Retry failed: {error}"),
            ),
        ),
        _ => return None,
    };
    Some(PiEvent::Retry {
        active,
        level,
        message,
    })
}
