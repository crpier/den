use super::{State, Submission, Workspace};
use crate::{
    document::Transaction,
    editing::registers::{RegisterKind, RegisterName, RegisterValue},
};

#[cfg(test)]
mod tests;

impl Workspace {
    pub(super) fn stash_pi_draft(&mut self) {
        if !self.document.is_pi_draft() {
            self.message = "Focus the Pi draft before stashing".into();
            return;
        }
        if matches!(self.pi.state, State::Closing | State::Switching)
            || self.pi.submission
                == Some(Submission::Buffer(
                    self.active_document_id(),
                    self.document.revision(),
                ))
        {
            self.message = "Wait for the Pi request to finish; draft kept".into();
            return;
        }
        let len = self.document.len();
        if len == 0 {
            self.message = "Pi draft is empty".into();
            return;
        }
        let Some((letter, name)) = ('a'..='z')
            .filter_map(|letter| Some((letter, RegisterName::parse(letter)?)))
            .find(|&(_, name)| self.registers.get(Some(name)).is_none())
        else {
            self.message = "All named registers are occupied; clear one in :registers".into();
            return;
        };
        let value =
            RegisterValue::from_content(self.document.rich_content(), RegisterKind::Characterwise);
        self.registers.write(Some(name), value, true);
        if self
            .editor()
            .apply_edits(Transaction::replace(0..len, ""), 0)
        {
            self.message = format!("Stashed Pi draft in [{letter}] · s\" to recover");
        }
    }
}
