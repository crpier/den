//! Native Pi settings commands. Pi determines available levels and cycle order.
use serde_json::{Value, json};

use super::{PiEvent, PiModel, brief};

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub enum PiControl {
    ListThinking,
    SetThinking {
        level: String,
        model: Option<PiModel>,
    },
    CycleThinking,
    CycleModel,
    New,
}

pub struct PiThinkingLevels {
    pub(crate) levels: Vec<String>,
    pub(crate) current: Option<String>,
}

impl PiControl {
    pub(super) fn command(&self) -> &'static str {
        match self {
            Self::ListThinking => "get_available_thinking_levels",
            Self::SetThinking { .. } => "set_thinking_level",
            Self::CycleThinking => "cycle_thinking_level",
            Self::CycleModel => "cycle_model",
            Self::New => "new_session",
        }
    }

    pub(super) fn wire(&self, id: &str) -> Value {
        let mut wire = json!({"type": self.command(), "id": id});
        if let Self::SetThinking { level, .. } = self {
            wire["level"] = json!(level);
        }
        wire
    }

    pub(super) fn refused(self, reason: String, busy: bool) -> PiEvent {
        match self {
            Self::ListThinking => PiEvent::ThinkingLevels(Err(reason)),
            Self::New => PiEvent::SwitchRefused { reason, busy },
            _ => PiEvent::Notice(reason),
        }
    }

    pub(super) fn finish(self, data: &Value, current: Option<String>, busy: bool) -> ControlReply {
        let (notice, refresh_state) = match self {
            Self::ListThinking => {
                return ControlReply::Report {
                    event: PiEvent::ThinkingLevels(
                        available_levels(data).map(|levels| PiThinkingLevels { levels, current }),
                    ),
                    refresh_state: false,
                };
            }
            Self::New => {
                return match data["cancelled"].as_bool() {
                    Some(false) => ControlReply::Fresh,
                    Some(true) => ControlReply::Report {
                        event: self.refused("Pi canceled the new session; draft kept".into(), busy),
                        refresh_state: false,
                    },
                    // A successful RPC with no valid cancellation flag leaves the
                    // attached identity uncertain. Do not send to either session.
                    None => ControlReply::Uncertain,
                };
            }
            Self::CycleModel if data.is_null() => ("No other Pi model to cycle to".into(), false),
            Self::CycleModel => (
                PiModel::parse(&data["model"]).map_or_else(
                    || "Pi model cycled".into(),
                    |model| format!("Pi model: {}", model.label()),
                ),
                true,
            ),
            Self::CycleThinking if data.is_null() => (
                "The current Pi model has no other thinking level".into(),
                false,
            ),
            Self::CycleThinking => (
                thinking_level(&data["level"]).map_or_else(
                    || "Pi thinking level cycled".into(),
                    |level| format!("Pi thinking: {level}"),
                ),
                true,
            ),
            Self::SetThinking { .. } => ("Pi thinking level updated".into(), true),
        };
        ControlReply::Report {
            event: PiEvent::Notice(notice),
            refresh_state,
        }
    }
}

pub(super) enum ControlReply {
    Fresh,
    Uncertain,
    Report { event: PiEvent, refresh_state: bool },
}

pub(super) fn thinking_level(value: &Value) -> Option<String> {
    let level = value.as_str()?;
    (!level.is_empty()
        && level.len() <= 32
        && level
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'))
    .then(|| level.to_owned())
}

fn available_levels(value: &Value) -> Result<Vec<String>, String> {
    let levels = value["levels"]
        .as_array()
        .filter(|levels| levels.len() <= 32)
        .ok_or_else(|| "Pi returned an invalid thinking level list".to_owned())?;
    let mut available = Vec::with_capacity(levels.len());
    for value in levels {
        let level = thinking_level(value)
            .ok_or_else(|| "Pi returned an invalid thinking level".to_owned())?;
        if !available.contains(&level) {
            available.push(level);
        }
    }
    Ok(available)
}

pub(super) fn failure(control: PiControl, error: &str, busy: bool) -> PiEvent {
    let action = match control {
        PiControl::ListThinking => "list Pi thinking levels",
        PiControl::SetThinking { .. } | PiControl::CycleThinking => "change Pi thinking level",
        PiControl::CycleModel => "cycle Pi model",
        PiControl::New => "start a fresh Pi session",
    };
    control.refused(format!("Cannot {action}: {}", brief(error)), busy)
}
