use super::*;

fn open_saved(workspace: &mut Workspace, leaf: &str) {
    let first = work(action(workspace, PiHistoryAction::Open));
    let Some(PiRequest::HistoryLeaf {
        request: serial, ..
    }) = workspace.finish_pi_history(first.run())
    else {
        panic!("expected Pi leaf probe");
    };
    workspace.finish_pi_history_leaf(serial, Ok(Some(leaf.into())));
    let page = workspace.next_pi_history_page().unwrap();
    assert!(workspace.finish_pi_history(page.run()).is_none());
    assert!(workspace.pi_history_focused());
}

#[test]
fn pi_display_saved_modes_follow_the_snapshot_but_individual_folds_do_not() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("display.jsonl");
    let mut entries = Vec::new();
    let mut parent = None;
    for label in ["older", "newer"] {
        let prompt = format!("{label}-prompt");
        let reply = format!("{label}-reply");
        let tool_result = format!("{label}-result");
        entries.push(message(&prompt, parent.as_deref(), "Inspect the work"));
        entries.push(assistant(
            &reply,
            &prompt,
            json!([
                {"type":"thinking", "thinking":format!("Thinking on {label} page")},
                {"type":"toolCall", "id":"read", "name":"read", "arguments":{"path":format!("{label}.rs")}},
            ]),
        ));
        entries.push(result(
            &tool_result,
            &reply,
            "read",
            "read",
            "Output",
            false,
        ));
        parent = Some(tool_result);
        for number in 0..PAGE_ENTRIES - 3 {
            let id = format!("{label}-filler-{number}");
            entries.push(message(&id, parent.as_deref(), "Later plain message"));
            parent = Some(id);
        }
    }
    fixture(&path, &entries);
    let leaf = parent.unwrap();
    let original = fs::read(&path).unwrap();
    let mut w = attached(&path);
    let live = w.active_document_id();
    let live_text = saved_text(&w);
    assert!(w.focus_pi_draft());
    let draft = w.active_document_id();
    open_saved(&mut w, &leaf);
    let reader = w.active_document_id();
    assert_eq!(w.pi_history_page(reader), Some((1, 2)));

    w.land_at(saved_text(&w).find("Saved snapshot").unwrap());
    w.prepare_active_viewport();
    assert!(w.view.top_line > 4, "folds should be offscreen");
    keys(&mut w, "  t");
    keys(&mut w, "  T");
    assert_eq!(w.take_feedback(), "Thinking text: shown (saved)");
    assert!(
        w.document
            .line(w.cursor_line())
            .starts_with("Saved snapshot")
    );
    assert!(w.prompt().is_none());
    let newer = saved_text(&w);
    assert!(newer.contains("Thinking on newer page"));
    assert!(newer.contains("▸ Tools"));

    w.land_at(newer.find("▸ Tools").unwrap());
    assert!(w.handle(Input::Enter).is_none());
    assert!(saved_text(&w).contains("▾ Tools"));
    assert!(w.take_feedback().is_empty());
    w.land_at(saved_text(&w).find("▾ Pi thinking").unwrap());
    assert!(w.handle(Input::Enter).is_none());
    assert!(!saved_text(&w).contains("Thinking on newer page"));
    assert!(w.take_feedback().is_empty());

    assert!(w.focus_pi_draft());
    assert_eq!(w.active_document_id(), draft);
    assert!(matches!(
        w.change_pi_tools(None),
        Some(Effect::Pi(PiRequest::Tools(None)))
    ));
    assert!(matches!(
        w.toggle_pi_thinking(),
        Some(Effect::Pi(PiRequest::ToggleThinking))
    ));
    assert!(w.focus_buffer_window(reader));
    assert!(saved_text(&w).contains("▾ Tools"));
    assert!(!saved_text(&w).contains("Thinking on newer page"));

    let older = work(action(&mut w, PiHistoryAction::Older));
    assert!(w.finish_pi_history(older.run()).is_none());
    assert_eq!(w.pi_history_page(reader), Some((2, 2)));
    assert!(saved_text(&w).contains("Thinking on older page"));
    assert!(saved_text(&w).contains("▸ Tools"));
    let forward = work(action(&mut w, PiHistoryAction::Newer));
    assert!(w.finish_pi_history(forward.run()).is_none());
    assert_eq!(saved_text(&w), newer);

    w.land_at(newer.find("▾ Pi thinking").unwrap());
    assert!(w.handle(Input::Enter).is_none());
    let individually_collapsed = saved_text(&w);
    keys(&mut w, "  T");
    assert_eq!(w.take_feedback(), "Thinking text: collapsed (saved)");
    assert_eq!(saved_text(&w), individually_collapsed);
    keys(&mut w, "  t");
    assert_eq!(w.take_feedback(), "Tools: expanded (saved)");
    keys(&mut w, "  t");
    assert_eq!(w.take_feedback(), "Tools: collapsed (saved)");

    keys(&mut w, ":messages");
    assert!(w.handle(Input::Enter).is_none());
    let (label, messages, _) = w.active_report().unwrap();
    assert_eq!(label, "MESSAGES");
    assert!(messages.iter().any(|row| row == "Tools: summary (saved)"));
    assert!(
        messages
            .iter()
            .any(|row| row == "Thinking text: shown (saved)")
    );
    w.handle(Input::Escape);
    keys(&mut w, "  t  T");
    assert_eq!(saved_text(&w), newer);

    assert!(action(&mut w, PiHistoryAction::Live).is_none());
    assert_eq!(w.active_document_id(), live);
    assert_eq!(saved_text(&w), live_text);
    // Reopening from live builds a new snapshot, not another page of the old one.
    w.land_at(w.document.line_start(0));
    open_saved(&mut w, &leaf);
    assert!(saved_text(&w).contains("▸ Pi thinking"));
    assert!(saved_text(&w).contains("▸ Read newer.rs"));
    assert_eq!(fs::read(path).unwrap(), original);
}
