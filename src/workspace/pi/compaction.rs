//! Pi reports an attempt's outcome as an event and, for manual RPC, an acknowledgement.
use serde_json::Value;

use super::brief;

pub(super) enum End {
    Completed,
    Canceled,
    Failed(String),
    Unconfirmed,
}

impl End {
    pub(super) fn parse(event: &Value) -> Self {
        if event["aborted"] == true {
            Self::Canceled
        } else if let Some(reason) = event["errorMessage"].as_str() {
            Self::Failed(cause(reason).to_owned())
        } else if event["result"]["summary"].is_string() {
            Self::Completed
        } else {
            Self::Unconfirmed
        }
    }

    pub(super) fn reason(&self) -> Option<&str> {
        match self {
            Self::Completed => None,
            Self::Canceled => Some("Canceled"),
            Self::Failed(reason) => Some(reason),
            Self::Unconfirmed => Some("Pi did not confirm a compaction result"),
        }
    }
}

fn cause(error: &str) -> &str {
    // Native Pi decorates compaction_end.errorMessage but sends the bare
    // exception in the response to compact. Reconcile those two signals here.
    error.strip_prefix("Compaction failed: ").unwrap_or(error)
}

pub(super) fn resolve(end: Option<&End>, response: &Value) -> Result<(), String> {
    let rpc_error = (response["success"] != true)
        .then(|| response["error"].as_str())
        .flatten();
    match (end, rpc_error) {
        (Some(End::Canceled), None | Some("Compaction cancelled" | "Compaction canceled")) => {
            Err("Canceled".into())
        }
        (Some(End::Canceled), Some(error)) => Err(format!("Canceled · RPC: {}", brief(error))),
        (Some(End::Failed(reason)), Some(error)) if reason != error && reason != cause(error) => {
            Err(format!("{} · RPC: {}", brief(reason), brief(error)))
        }
        (Some(End::Failed(reason)), _) => Err(reason.to_owned()),
        (_, Some(error)) => Err(error.to_owned()),
        (_, None) if response["success"] != true => Err("Pi request failed".into()),
        (Some(End::Completed), None) => Ok(()),
        (None, None) if response["data"]["summary"].is_string() => Ok(()),
        _ => Err("Pi did not confirm a compaction result".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pi_compaction_reconciles_native_refusals_without_repeating_the_cause() {
        for reason in [
            "Already compacted",
            "Nothing to compact (session too small)",
        ] {
            let end = End::parse(&json!({"errorMessage": format!("Compaction failed: {reason}")}));
            let response = json!({"success": false, "error": reason});
            assert_eq!(resolve(Some(&end), &response), Err(reason.into()));
            assert_eq!(resolve(None, &response), Err(reason.into()));
        }
        let end = End::parse(&json!({"errorMessage": "Compaction failed: Provider said no"}));
        let response = json!({"success": false, "error": "RPC reported a separate error"});
        assert_eq!(
            resolve(Some(&end), &response),
            Err("Provider said no · RPC: RPC reported a separate error".into())
        );
    }

    #[test]
    fn pi_compaction_cancellation_and_success_have_different_outcomes() {
        let canceled = End::parse(&json!({"aborted": true}));
        let response = json!({"success": false, "error": "Compaction cancelled"});
        assert_eq!(resolve(Some(&canceled), &response), Err("Canceled".into()));
        let response = json!({"success": false, "error": "Provider denied the operation"});
        assert_eq!(
            resolve(Some(&canceled), &response),
            Err("Canceled · RPC: Provider denied the operation".into())
        );
        let complete = End::parse(&json!({"result": {"summary": "Past work"}}));
        assert_eq!(resolve(Some(&complete), &json!({"success": true})), Ok(()));
        assert!(resolve(None, &json!({"success": true})).is_err());
        let response = json!({"success": true, "data": {"summary": "Past work"}});
        assert_eq!(resolve(None, &response), Ok(()));
    }

    #[tokio::test]
    async fn pi_compaction_wire_refusal_has_one_result_and_one_transcript_row() {
        use super::super::{PiAction, PiEvent, run_child};
        use std::{process::Stdio, time::Duration};
        use tokio::{process::Command, sync::mpsc, time::timeout};

        let directory = tempfile::tempdir().unwrap();
        let child = Command::new("/bin/sh")
            .args(["-c", r#"
                while IFS= read -r line; do
                    case "$line" in
                        *'"type":"get_messages"'*)
                            printf '%s\n' '{"type":"response","id":"history","success":true,"data":{"messages":[]}}';;
                        *'"type":"get_state"'*)
                            printf '%s\n' '{"type":"response","id":"state","success":true,"data":{"isStreaming":false,"isCompacting":false,"pendingMessageCount":0}}';;
                        *'"type":"compact"'*)
                            printf '%s\n' \
                                '{"type":"compaction_start","reason":"manual"}' \
                                '{"type":"compaction_end","reason":"manual","aborted":false,"errorMessage":"Compaction failed: Nothing to compact (session too small)"}' \
                                '{"type":"response","id":"compact:1","command":"compact","success":false,"error":"Nothing to compact (session too small)"}';;
                    esac
                done
            "#])
            .current_dir(directory.path())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (actions, action_rx) = mpsc::channel(8);
        let (updates, mut rx) = mpsc::channel(16);
        let runtime = tokio::spawn(async move { run_child(child, action_rx, &updates, 1).await });
        timeout(Duration::from_secs(5), async {
            while !matches!(rx.recv().await.unwrap().event, PiEvent::Ready) {}
            actions
                .send(PiAction::Compact {
                    id: 17,
                    instructions: String::new(),
                    since: 0,
                })
                .await
                .unwrap();
            let mut matching_results = 0;
            let mut transcript = String::new();
            loop {
                match rx.recv().await.unwrap().event {
                    PiEvent::CompactFinished { id: 17, result } => {
                        assert_eq!(result, Err("Nothing to compact (session too small)".into()));
                        matching_results += 1;
                    }
                    PiEvent::View(document) => transcript = document.snapshot().to_string(),
                    PiEvent::Feedback { message, .. } | PiEvent::Notice(message) => {
                        panic!("a manual refusal must not also publish generic feedback: {message}")
                    }
                    PiEvent::Ready => break,
                    _ => {}
                }
            }
            assert_eq!(matching_results, 1);
            assert_eq!(
                transcript
                    .matches("Compaction: Nothing to compact (session too small)")
                    .count(),
                1
            );
            assert!(!transcript.contains("Compaction failed"));
            actions.send(PiAction::Shutdown).await.unwrap();
            runtime.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }
}
