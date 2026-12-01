//! Throttle automatic scans and keep subprocess and dictionary I/O off input dispatch.
use den::workspace::{SpellRequest, SpellResponse, Workspace};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, task::JoinHandle};

#[derive(Clone, Copy)]
enum Slot {
    Check,
    Suggestion(u64),
    Dictionary,
}

pub(crate) struct SpellRuntime {
    directory: Option<PathBuf>,
    sender: mpsc::Sender<(Slot, SpellResponse)>,
    receiver: mpsc::Receiver<(Slot, SpellResponse)>,
    check: Option<JoinHandle<()>>,
    suggestion: Option<(u64, JoinHandle<()>)>,
    dictionary: Option<JoinHandle<()>>,
    due: Option<Instant>,
}

impl SpellRuntime {
    pub(crate) fn new(directory: Option<PathBuf>) -> Self {
        let (sender, receiver) = mpsc::channel(3);
        Self {
            directory,
            sender,
            receiver,
            check: None,
            suggestion: None,
            dictionary: None,
            due: None,
        }
    }

    pub(crate) fn input(&mut self) {
        self.due = Some(Instant::now() + Duration::from_millis(150));
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.check.is_none().then_some(self.due).flatten()
    }

    pub(crate) fn schedule(&mut self, workspace: &mut Workspace) {
        if self
            .suggestion
            .as_ref()
            .is_some_and(|(id, _)| !workspace.spell_suggestion_pending(*id))
            && let Some((_, task)) = self.suggestion.take()
        {
            task.abort();
        }
        if self.check.is_none() && self.due.is_none_or(|due| due <= Instant::now()) {
            self.due = None;
            if let Some(request) = workspace.next_spell_check() {
                self.check = Some(self.spawn(Slot::Check, request));
            }
        }
    }

    pub(crate) fn request(&mut self, request: SpellRequest) {
        if let Some(id) = request.suggestion_id() {
            if let Some((_, task)) = self.suggestion.take() {
                task.abort();
            }
            self.suggestion = Some((id, self.spawn(Slot::Suggestion(id), request)));
        } else {
            // The workspace accepts a second dictionary update only after receiving this one.
            self.dictionary = Some(self.spawn(Slot::Dictionary, request));
        }
    }

    fn spawn(&self, slot: Slot, request: SpellRequest) -> JoinHandle<()> {
        let tx = self.sender.clone();
        let directory = self.directory.clone();
        tokio::spawn(async move {
            let _ = tx.send((slot, request.run(directory).await)).await;
        })
    }

    pub(crate) async fn receive(&mut self) -> SpellResponse {
        let (slot, response) = self.receiver.recv().await.expect("runtime owns a sender");
        match slot {
            Slot::Check => self.check = None,
            Slot::Dictionary => self.dictionary = None,
            Slot::Suggestion(id)
                if self
                    .suggestion
                    .as_ref()
                    .is_some_and(|(pending, _)| id == *pending) =>
            {
                self.suggestion = None
            }
            Slot::Suggestion(_) => {}
        }
        response
    }

    /// Restore the terminal before waiting for an explicit personal dictionary write.
    pub(crate) async fn shutdown(mut self) {
        if let Some(task) = self.check.take() {
            task.abort();
        }
        if let Some((_, task)) = self.suggestion.take() {
            task.abort();
        }
        if let Some(task) = self.dictionary.take() {
            // Canceled suggestion replies may have filled the channel. Dropping
            // its receiver allows the dictionary job to finish regardless.
            drop(self.receiver);
            let _ = task.await;
        }
    }
}
