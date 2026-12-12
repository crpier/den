use std::process::Stdio;

use tokio::{process::Command, sync::mpsc, time::timeout};

use super::*;
use crate::workspace::pi::{PiAction, PiUpdate, run_child};

async fn event(updates: &mut mpsc::Receiver<PiUpdate>) -> PiEvent {
    timeout(Duration::from_secs(3), updates.recv())
        .await
        .expect("fake Pi timed out")
        .expect("fake Pi disconnected")
        .event
}

async fn question(updates: &mut mpsc::Receiver<PiUpdate>) -> PiQuestion {
    loop {
        if let PiEvent::Question(question) = event(updates).await {
            return question;
        }
    }
}

#[tokio::test]
async fn pi_rpc_dialogs_notifications_and_timeout() {
    // These are newline-delimited records sent through the real worker pipes.
    // Use no Pi binary, extensions, provider accounts, or session files.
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
    let (updates, mut events) = mpsc::channel(32);
    let generation = 9;
    let worker = tokio::spawn(async move { run_child(child, inbox, &updates, generation).await });
    let send = |sequence, answer, generation| {
        actions
            .try_send(PiAction::Reply(PiReply {
                generation,
                sequence,
                answer,
            }))
            .unwrap();
    };

    loop {
        if let PiEvent::Feedback { level, message } = event(&mut events).await {
            assert_eq!(level, PiNoticeLevel::Warning);
            assert_eq!(message, "mock notice");
            break;
        }
    }
    assert!(
        matches!(event(&mut events).await, PiEvent::ExtensionStatus { key, text: Some(text) } if key == "mock" && text == "working")
    );
    assert!(
        matches!(event(&mut events).await, PiEvent::ExtensionStatus { key, text: None } if key == "mock")
    );
    assert!(
        matches!(event(&mut events).await, PiEvent::Retry { active: Some(active), level: PiNoticeLevel::Warning, message } if active == "Retry 1/3" && message.contains("overloaded"))
    );
    assert!(
        matches!(event(&mut events).await, PiEvent::Retry { active: None, level: PiNoticeLevel::Error, message } if message.contains("unavailable"))
    );

    let select = question(&mut events).await;
    assert!(
        matches!(select.kind, PiQuestionKind::Select(ref values) if values == &["first", "second\nline"])
    );
    send(select.sequence, PiAnswer::Choice(0), generation - 1); // Old generation.
    send(select.sequence, PiAnswer::Choice(99), generation); // Invalid choice index.
    send(select.sequence, PiAnswer::Choice(1), generation);
    let confirm = question(&mut events).await;
    assert!(
        matches!(confirm.kind, PiQuestionKind::Confirm { ref message } if message == "details")
    );
    send(select.sequence, PiAnswer::Confirmed(true), generation); // Old request, same process.
    send(confirm.sequence, PiAnswer::Confirmed(false), generation);
    let input = question(&mut events).await;
    assert!(
        matches!(input.kind, PiQuestionKind::Input { ref placeholder } if placeholder == "hint")
    );
    send(
        input.sequence,
        PiAnswer::Text("not\nsingle line".into()),
        generation,
    );
    send(input.sequence, PiAnswer::Text(String::new()), generation); // Empty isn't cancellation.
    let editor = question(&mut events).await;
    assert!(matches!(editor.kind, PiQuestionKind::Editor { ref prefill } if prefill == "a\nb"));
    send(
        editor.sequence,
        PiAnswer::Text("one\ntwo\n".into()),
        generation,
    );
    let expiring = question(&mut events).await;
    assert!(matches!(expiring.kind, PiQuestionKind::Confirm { .. }));
    loop {
        if let PiEvent::QuestionClosed {
            sequence,
            timed_out,
        } = event(&mut events).await
        {
            assert_eq!(sequence, expiring.sequence);
            assert!(timed_out);
            break;
        }
    }
    let last = question(&mut events).await;
    send(expiring.sequence, PiAnswer::Confirmed(true), generation);
    send(last.sequence, PiAnswer::Cancelled, generation);
    loop {
        if let PiEvent::QuestionClosed {
            sequence,
            timed_out,
        } = event(&mut events).await
        {
            assert_eq!(sequence, last.sequence);
            assert!(!timed_out);
            break;
        }
    }
    actions.send(PiAction::Shutdown).await.unwrap();
    assert!(
        timeout(Duration::from_secs(7), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_none()
    );
}
