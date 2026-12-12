use std::process::Stdio;

use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::timeout};

use super::super::{PiAction, PiEvent, PiResume, PiUpdate, RPC_TIMEOUT, run_child};

const GENERATION: u64 = 17;

struct MockPi {
    actions: mpsc::Sender<PiAction>,
    events: mpsc::Receiver<PiUpdate>,
    worker: JoinHandle<std::io::Result<Option<PiResume>>>,
}

impl MockPi {
    fn start() -> Self {
        let child = Command::new("sh")
            .arg("-c")
            .arg(include_str!("mock_rpc.sh"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (actions, inbox) = mpsc::channel(8);
        let (updates, events) = mpsc::channel(8);
        let worker =
            tokio::spawn(async move { run_child(child, inbox, &updates, GENERATION).await });
        Self {
            actions,
            events,
            worker,
        }
    }

    async fn until<T>(
        &mut self,
        wait: std::time::Duration,
        filter: impl Fn(PiEvent) -> Option<T>,
    ) -> T {
        timeout(wait, async {
            loop {
                let update = self.events.recv().await.expect("mock Pi disconnected");
                assert_eq!(update.generation, GENERATION);
                if let Some(value) = filter(update.event) {
                    return value;
                }
            }
        })
        .await
        .expect("mock Pi test timed out")
    }

    async fn query(&mut self, id: u64, since: &str) -> Result<Option<String>, String> {
        self.actions
            .send(PiAction::HistoryLeaf {
                request: id,
                since: since.into(),
            })
            .await
            .unwrap();
        self.until(RPC_TIMEOUT + RPC_TIMEOUT / 2, |event| match event {
            PiEvent::HistoryLeaf { request, result } => {
                assert_eq!(request, id);
                Some(result)
            }
            _ => None,
        })
        .await
    }

    async fn shutdown(self) {
        self.actions.send(PiAction::Shutdown).await.unwrap();
        assert!(
            timeout(RPC_TIMEOUT, self.worker)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn bounded_history_query_and_live_tool_update_during_a_turn() {
    let mut pi = MockPi::start();
    pi.until(RPC_TIMEOUT, |event| {
        matches!(event, PiEvent::Busy).then_some(())
    })
    .await;
    assert_eq!(
        pi.query(3, "disk-tail").await.unwrap().as_deref(),
        Some("active-branch")
    );
    pi.until(RPC_TIMEOUT, |event| {
        let PiEvent::View(document) = event else {
            return None;
        };
        let details = &document.rendered_markdown()?.pi_details;
        details
            .values()
            .any(|detail| {
                detail
                    .result
                    .as_ref()
                    .is_some_and(|result| result.partial && result.text.as_ref() == "tool progress")
            })
            .then_some(())
    })
    .await;
    assert_eq!(
        pi.query(3, "").await.unwrap_err(),
        "Invalid saved Pi entry ID"
    );
    let bad_cursor = pi.query(4, "bad-cursor").await.unwrap_err();
    assert_eq!(bad_cursor, "Entry not found: bad-cursor");
    assert!(
        pi.query(5, "missing-leaf")
            .await
            .unwrap_err()
            .contains("invalid history leaf ID")
    );
    assert!(
        pi.query(6, "oversized")
            .await
            .unwrap_err()
            .contains("RPC limit")
    );
    assert_eq!(pi.query(7, "recover").await.unwrap(), None);
    pi.shutdown().await;
}

#[tokio::test]
async fn history_query_timeout_and_late_reply_do_not_block_the_worker() {
    let mut pi = MockPi::start();
    assert!(pi.query(9, "slow").await.unwrap_err().contains("timed out"));
    // The logical ID can be reused; the late wire reply must not match this query.
    assert_eq!(pi.query(9, "recover").await.unwrap(), None);
    pi.shutdown().await;
}
