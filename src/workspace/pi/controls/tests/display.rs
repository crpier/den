use super::*;

#[tokio::test]
async fn pi_display_live_feedback_reports_rapid_changes_even_with_no_folds() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("existing.jsonl"),
        "{\"type\":\"session\",\"id\":\"existing\"}\n",
    )
    .unwrap();
    let (mut w, generation) = open_pi();
    let child = Command::new("python3")
        .args(["-I", "-S", "-c", include_str!("../mock_rpc.py")])
        .current_dir(root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (actions, inbox) = mpsc::channel(8);
    let (updates, mut events) = mpsc::channel(32);
    let worker = tokio::spawn(async move { run_child(child, inbox, &updates, generation).await });
    ready(&mut w, &mut events, &actions).await;
    w.layout_panes(26, 18);
    keys(&mut w, "iunsent draft\x1b");
    let draft = w.active_document_id();
    let cursor = w.view.cursor;

    for sequence in [" pT", " pt", " pt", " pt", " pT"] {
        let action = match keys(&mut w, sequence) {
            Some(Effect::Pi(PiRequest::Tools(None))) => PiAction::Tools(None),
            Some(Effect::Pi(PiRequest::ToggleThinking)) => PiAction::ToggleThinking,
            _ => panic!("expected a live display request"),
        };
        actions.send(action).await.unwrap();
    }
    let confirmations = [
        "Thinking text: shown (live)",
        "Tools: summary (live)",
        "Tools: expanded (live)",
        "Tools: collapsed (live)",
        "Thinking text: collapsed (live)",
    ];
    timeout(Duration::from_secs(3), async {
        for expected in confirmations {
            loop {
                let event = events.recv().await.expect("fake Pi disconnected");
                let display = matches!(event.event, PiEvent::Notice(_));
                assert!(w.finish_pi(event).is_none());
                if display {
                    assert_eq!(w.take_feedback(), expected);
                    break;
                }
            }
        }
    })
    .await
    .expect("display feedback timed out");
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.view.cursor, cursor);
    assert_eq!(w.document.snapshot().to_string(), "unsent draft");
    assert_eq!(w.pi_thinking(), Some("low"));
    assert!(w.prompt().is_none() && w.picker().is_none());
    keys(&mut w, ":messages\n");
    let (label, messages, _) = w.active_report().unwrap();
    assert_eq!(label, "MESSAGES");
    assert!(
        messages
            .iter()
            .take(5)
            .map(String::as_str)
            .eq(confirmations.into_iter().rev())
    );

    actions.send(PiAction::Shutdown).await.unwrap();
    assert!(
        timeout(Duration::from_secs(3), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_none()
    );
}
