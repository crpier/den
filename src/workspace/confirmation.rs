//! Input handoffs for decisions that must not accept a key from an older owner
//! or from a frame that did not show the current target and choices.
use super::{DocumentId, InputOwner, PaneId, Workspace};
use crate::editing::Input;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    BufferClose(DocumentId, Option<u64>),
    TabClose(DocumentId, Option<u64>, bool),
    AgentClose,
    Annotation { excerpt: bool, reference: bool },
    PiQuestion { attachment: u64, sequence: u64 },
    GitStage,
    Explorer(PaneId, DocumentId, u64),
    Exploration,
}

/// Identifies a decision in one terminal layout, not merely its dialog kind.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Decision {
    target: Target,
    generation: u64,
    layout: u64,
}

impl Decision {
    fn same_target(self, other: Self) -> bool {
        self.target == other.target && self.generation == other.generation
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Cancel,
    Approve,
    Leave,
}

impl Target {
    fn choice(self, input: &Input) -> Option<Choice> {
        use Choice::*;
        use Input::*;
        if matches!(input, Escape | Control('c')) {
            return Some(Cancel);
        }
        match (self, input) {
            (Self::GitStage | Self::Explorer(..), Char('q')) => Some(Cancel),
            (Self::GitStage, Char('s'))
            | (Self::Explorer(..) | Self::Exploration, Enter)
            | (Self::BufferClose(..), Char('s' | 'd'))
            | (Self::TabClose(..), Char('s' | 'd' | 'a') | Enter)
            | (Self::AgentClose, Char('k' | 'd'))
            | (Self::PiQuestion { .. }, Char('y' | 'Y' | 'n' | 'N'))
            | (Self::Annotation { excerpt: true, .. }, Char('e'))
            | (
                Self::Annotation {
                    reference: true, ..
                },
                Char('r'),
            ) => Some(Approve),
            // Go to the affected Explorer row without applying the plan.
            (Self::Explorer(..), Char('g')) => Some(Leave),
            _ => None,
        }
    }
}

struct Pending {
    decision: Decision,
    input: Input,
    choice: Choice,
}

#[derive(Default)]
pub(super) struct Confirmations {
    generation: u64,
    layout: u64,
    frame_size: Option<(u16, u16)>,
    drawn: Option<Decision>,
    fenced_delivery: bool,
    ready: Option<Decision>,
    fence: Option<Decision>,
    pending: Option<Pending>,
    // A repeat may outlive the review it was pressed in. Only a fresh press
    // of that key removes it; a different key (including Cancel) does not.
    held_choices: Vec<Input>,
}

/// How the frontend should deliver a key that may belong to a confirmation.
pub enum ConfirmationInput {
    Pass,
    Ignore,
    Queued,
}

impl Workspace {
    pub(crate) fn confirmation(&self) -> Option<Decision> {
        let pi_confirmation = self.pi_confirmation_identity();
        if !self.confirming_buffer_close()
            && !self.reviewing_git_stage()
            && !self.reviewing_explorer()
            && self.exploration_dialog().is_none()
            && pi_confirmation.is_none()
        {
            return None;
        }
        let revision = |id| self.document_by_id(id).map(|doc| doc.revision());
        let target = match self.input_owner() {
            InputOwner::Close => match self.tab_close_prompt() {
                Some((id, saving)) => Target::TabClose(id, revision(id), saving),
                None => {
                    let id = self.buffer_close_id()?;
                    Target::BufferClose(id, revision(id))
                }
            },
            InputOwner::AgentChoice => match self.agent_choice.as_ref()? {
                super::panes::AgentChoice::ClosePi => Target::AgentClose,
                super::panes::AgentChoice::Annotation {
                    excerpt, reference, ..
                } => Target::Annotation {
                    excerpt: excerpt.is_some(),
                    reference: reference.is_some(),
                },
            },
            InputOwner::PiQuestion => {
                let (attachment, sequence) = pi_confirmation?;
                Target::PiQuestion {
                    attachment,
                    sequence,
                }
            }
            InputOwner::GitStage => Target::GitStage,
            InputOwner::ExplorerReview => Target::Explorer(
                self.active_pane(),
                self.active_document_id(),
                self.document.revision(),
            ),
            InputOwner::ExplorationDialog
                if self.exploration_dialog()?.confirmation().is_some() =>
            {
                Target::Exploration
            }
            _ => return None,
        };
        Some(Decision {
            target,
            generation: self.confirmations.generation,
            layout: self.confirmations.layout,
        })
    }

    pub(super) fn renew_confirmation(&mut self) {
        self.confirmations.generation = self.confirmations.generation.wrapping_add(1);
    }

    pub(crate) fn begin_confirmation_frame(&mut self, width: u16, height: u16) {
        let size = (width, height);
        if self
            .confirmations
            .frame_size
            .replace(size)
            .is_some_and(|old| old != size)
        {
            self.invalidate_confirmation_layout();
        }
        self.confirmations.drawn = None;
    }

    pub(crate) fn report_confirmation_drawn(&mut self, decision: Option<Decision>) {
        self.confirmations.drawn =
            decision.filter(|decision| Some(*decision) == self.confirmation());
    }

    pub(crate) fn confirmation_choices_visible(&self) -> bool {
        // Non-rendering clients make decisions directly. Once a client renders,
        // it must show the current decision before sending an approval.
        self.confirmations.frame_size.is_none() && !self.confirmations.fenced_delivery
            || self
                .confirmations
                .drawn
                .is_some_and(|drawn| Some(drawn) == self.confirmation())
    }

    pub(crate) fn confirmation_warming_up(&self) -> bool {
        self.confirmations.fenced_delivery && self.confirmations.ready != self.confirmation()
    }

    /// Invalidate the old draw even if the latest frame already has the new size.
    pub fn invalidate_confirmation_layout(&mut self) {
        self.confirmations.layout = self.confirmations.layout.wrapping_add(1);
        self.confirmations.drawn = None;
    }

    /// Opt in to asynchronous delivery. Synchronous/headless input uses `handle`.
    pub fn use_confirmation_fences(&mut self) {
        self.confirmations.fenced_delivery = true;
    }

    /// Called before waiting for more input. A newer transport fence can also
    /// satisfy this request, but cannot arm a decision created after it.
    pub fn request_confirmation_fence(&mut self) -> bool {
        let Some(decision) = self.confirmation() else {
            return false;
        };
        let state = &mut self.confirmations;
        if state.fence == Some(decision) || state.ready == Some(decision) && state.pending.is_none()
        {
            return false;
        }
        state.fence = Some(decision);
        true
    }

    pub fn route_confirmation_input(
        &mut self,
        input: &Input,
        repeat: bool,
        other_handoff: bool,
    ) -> ConfirmationInput {
        use ConfirmationInput::*;
        let held = &mut self.confirmations.held_choices;
        if let Some(index) = held.iter().position(|key| key == input) {
            if repeat {
                return Ignore;
            }
            held.swap_remove(index);
        }
        let Some(decision) = self.confirmation() else {
            return if self.confirmations.fence.is_some() {
                Ignore
            } else {
                Pass
            };
        };
        let choice = decision.target.choice(input);
        if let Some(choice) = choice {
            self.confirmations.held_choices.push(input.clone());
            if repeat && choice != Choice::Cancel {
                return Ignore;
            }
            // Cancel does not need to be visible, and wins over a queued choice
            // even while entering the decision or draining a worker reply.
            if choice == Choice::Cancel
                || !other_handoff
                    && self.confirmations.fence.is_none()
                    && self.confirmations.ready == Some(decision)
                    && self.confirmations.pending.is_none()
                    && (choice == Choice::Leave || self.confirmation_choices_visible())
            {
                self.confirmations.pending = Some(Pending {
                    decision,
                    input: input.clone(),
                    choice,
                });
                return Queued;
            }
            return Ignore;
        }
        if self.confirmations.fence.is_some()
            || self.confirmations.ready != Some(decision)
            || self.confirmations.pending.is_some()
            || other_handoff
        {
            Ignore
        } else {
            Pass
        }
    }

    /// Deliver Cancel before applying worker replies held at the transport fence.
    pub fn confirmation_input_drained(&mut self) -> Option<Input> {
        let current = self.confirmation();
        if let Some(fenced) = self.confirmations.fence.take()
            && current == Some(fenced)
        {
            self.confirmations.ready = Some(fenced);
        }
        if self.confirmations.pending.as_ref()?.choice != Choice::Cancel {
            return None;
        }
        let cancel = self.confirmations.pending.take()?;
        current.filter(|current| current.same_target(cancel.decision))?;
        Some(cancel.input)
    }

    /// Deliver an approval only after checking again against the current owner,
    /// target and draw. A held worker reply may have changed any of these.
    pub fn take_confirmed_input(&mut self) -> Option<Input> {
        let pending = self.confirmations.pending.take()?;
        let current = self.confirmation()?;
        (pending.choice != Choice::Cancel
            && pending.decision == current
            && self.confirmations.ready == Some(current)
            && (pending.choice == Choice::Leave || self.confirmation_choices_visible()))
        .then_some(pending.input)
    }

    pub fn confirmation_owns_input(&self) -> bool {
        self.confirmation().is_some()
    }
}
