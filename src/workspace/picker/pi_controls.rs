use std::{sync::Arc, sync::atomic::AtomicBool};

use super::{Candidate, Picker, Source, Target, Workspace, filter};
use crate::workspace::pi::{PiModel, PiThinkingLevels};

impl Workspace {
    pub(in crate::workspace) fn start_pi_models_picker(&mut self) {
        self.start_pi_choice_picker(Source::PiModels, "Listing models from Pi…");
    }

    pub(in crate::workspace) fn start_pi_thinking_picker(&mut self) {
        self.start_pi_choice_picker(Source::PiThinking, "Listing thinking levels from Pi…");
    }

    fn start_pi_choice_picker(&mut self, source: Source, pending: &str) {
        self.cancel_open();
        self.cancel_clipboard_paste();
        let mut picker = Picker::new(source);
        picker.error = Some(pending.into());
        self.picker = Some(picker);
    }

    pub(in crate::workspace) fn finish_pi_models_picker(
        &mut self,
        epoch: u64,
        result: Result<(Vec<PiModel>, Option<PiModel>), String>,
    ) {
        let choices = result.map(|(models, current)| {
            models
                .into_iter()
                .map(|model| Candidate {
                    label: model.label(),
                    target: Target::PiModel {
                        current: current.as_ref() == Some(&model),
                        model,
                        epoch,
                    },
                })
                .collect()
        });
        self.finish_pi_choice_picker(Source::PiModels, choices, "Pi has no available models");
    }

    pub(in crate::workspace) fn finish_pi_thinking_picker(
        &mut self,
        epoch: u64,
        model: Option<PiModel>,
        result: Result<PiThinkingLevels, String>,
    ) {
        let choices = result.map(|PiThinkingLevels { levels, current }| {
            levels
                .into_iter()
                .map(|level| Candidate {
                    label: level.clone(),
                    target: Target::PiThinking {
                        current: current.as_ref() == Some(&level),
                        level,
                        model: model.clone(),
                        epoch,
                    },
                })
                .collect()
        });
        self.finish_pi_choice_picker(
            Source::PiThinking,
            choices,
            "Pi reports no thinking levels for this model",
        );
    }

    fn finish_pi_choice_picker(
        &mut self,
        source: Source,
        result: Result<Arc<[Candidate]>, String>,
        empty: &str,
    ) {
        let mut picker = self.picker.as_mut();
        while let Some(p) = picker {
            if p.source != source {
                picker = p.previous_picker_mut();
                continue;
            }
            let candidates = match result {
                Ok(candidates) if !candidates.is_empty() => candidates,
                Ok(_) => {
                    p.error = Some(empty.into());
                    return;
                }
                Err(error) => {
                    p.error = Some(error);
                    return;
                }
            };
            // Preserve a filter typed before the RPC reply arrives.
            match filter(&candidates, p.query(), p.mode, &AtomicBool::new(false)) {
                Ok(matches) => {
                    p.matches = matches;
                    p.error = None;
                }
                Err(error) => {
                    p.matches.clear();
                    p.error = Some(error);
                }
            }
            p.selected = p
                .matches
                .iter()
                .position(|&i| {
                    matches!(
                        candidates[i].target,
                        Target::PiModel { current: true, .. }
                            | Target::PiThinking { current: true, .. }
                    )
                })
                .unwrap_or(0);
            p.candidates = Some(candidates);
            return;
        }
    }
}
