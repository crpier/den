//! Lifetime of Den's Pi RPC process; the workspace never owns subprocess handles.
use den::workspace::{PiAction, PiEvent, PiRequest, PiUpdate, Workspace, run_pi};
use tokio::{sync::mpsc, task::JoinHandle};

#[derive(Default)]
pub(crate) struct PiRuntime {
    child: Option<Session>,
}

struct Session {
    generation: u64,
    actions: mpsc::Sender<PiAction>,
    task: JoinHandle<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl PiRuntime {
    pub(crate) async fn shutdown(
        &mut self,
        updates: &mut mpsc::Receiver<PiUpdate>,
    ) -> Option<String> {
        let mut session = self.child.take()?;
        if session.task.is_finished() {
            return None;
        }
        tokio::time::timeout(std::time::Duration::from_secs(9), async {
            let close = session.actions.send(PiAction::Shutdown);
            tokio::pin!(close);
            loop {
                tokio::select! {
                    _ = &mut close => break,
                    update = updates.recv() => {
                        if let Some(PiUpdate { generation, event: PiEvent::Ended(error) }) = update
                            && generation == session.generation { return error; }
                    }
                }
            }
            loop {
                tokio::select! {
                    biased;
                    update = updates.recv() => {
                        if let Some(PiUpdate { generation, event: PiEvent::Ended(error) }) = update
                            && generation == session.generation { return error; }
                    }
                    _ = &mut session.task => return None,
                }
            }
        })
        .await
        .unwrap_or_else(|_| Some("Pi shutdown timed out; the subprocess was terminated".into()))
    }

    pub(crate) fn request(
        &mut self,
        request: PiRequest,
        updates: &mpsc::Sender<PiUpdate>,
        workspace: &mut Workspace,
    ) {
        let action = match request {
            PiRequest::Open {
                generation,
                directory,
                session,
            } => {
                let (tx, rx) = mpsc::channel(4);
                let task =
                    tokio::spawn(run_pi(generation, directory, session, rx, updates.clone()));
                self.child = Some(Session {
                    generation,
                    actions: tx,
                    task,
                });
                return;
            }
            PiRequest::Send(text) => PiAction::Send(text),
            PiRequest::ListModels => PiAction::ListModels,
            PiRequest::SetModel(model) => PiAction::SetModel(model),
            PiRequest::Name(name) => PiAction::Name(name),
            PiRequest::Tools(key) => PiAction::Tools(key),
            PiRequest::Abort => PiAction::Abort,
            PiRequest::Close => PiAction::Close,
            PiRequest::Switch(target) => PiAction::Switch(target),
            PiRequest::Quit => PiAction::Quit,
        };
        let Some(child) = &self.child else {
            return;
        };
        if let Err(error) = child.actions.try_send(action) {
            let notice = match error {
                mpsc::error::TrySendError::Closed(_) => {
                    PiEvent::Ended(Some("Pi disconnected; any unsent draft was kept".into()))
                }
                mpsc::error::TrySendError::Full(action) => PiEvent::DispatchFailed(action),
            };
            let _ = workspace.finish_pi(PiUpdate {
                generation: child.generation,
                event: notice,
            });
        }
    }
}
