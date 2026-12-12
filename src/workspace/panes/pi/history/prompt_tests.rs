use std::io::Write;

use serde_json::json;

use super::*;
use crate::editing::Input;

fn fixture(path: &Path, entries: &[Value]) {
    let mut file = File::create(path).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"session", "version":3, "id":"test"})
    )
    .unwrap();
    for entry in entries {
        writeln!(file, "{entry}").unwrap();
    }
}

fn user(id: &str, parent: Option<&str>, content: &str, timestamp: u64) -> Value {
    json!({"type":"message", "id":id, "parentId":parent,
        "message":{"role":"user", "content":[{"type":"text", "text":content}], "timestamp":timestamp}})
}

fn live(path: &Path, visible: &[Value]) -> Workspace {
    let mut transcript = Transcript::default();
    let messages = visible
        .iter()
        .map(|entry| &entry["message"])
        .collect::<Vec<_>>();
    transcript.load(&json!(messages)).unwrap();
    let mut workspace = Workspace::new(transcript.render(false).unwrap());
    workspace.pi.transcript = Some(workspace.active_document_id());
    workspace.pi.directory = path.parent().map(Path::to_owned);
    workspace.pi.session_file = Some(path.to_owned());
    workspace.pi.state = State::Idle;
    workspace.layout_panes(48, 12);
    workspace
}

fn keys(workspace: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        assert!(effect.is_none(), "unexpected early effect for {sequence}");
        effect = workspace.handle(Input::Char(key));
    }
    effect
}

fn work(effect: Option<Effect>) -> PiHistoryRequest {
    let Some(Effect::PiHistory(request)) = effect else {
        panic!("expected a history worker request");
    };
    request
}

fn start_index(workspace: &mut Workspace, work: PiHistoryRequest, tail: &str) -> u64 {
    let Some(PiRequest::HistoryLeaf { request, since }) = workspace.finish_pi_history(work.run())
    else {
        panic!("expected to verify Pi's native leaf");
    };
    assert_eq!(since, tail);
    request
}

fn complete_index(workspace: &mut Workspace, request: u64, active_leaf: &str) -> PiHistoryRequest {
    workspace.finish_pi_history_leaf(request, Ok(Some(active_leaf.to_owned())));
    workspace.next_pi_history_page().unwrap()
}

fn finish(workspace: &mut Workspace, request: PiHistoryRequest) {
    assert!(workspace.finish_pi_history(request.run()).is_none());
}

fn prompt(workspace: &Workspace, native_id: Option<&str>, body: &str) {
    let rendered = workspace.document.rendered_markdown().unwrap();
    let entry = rendered
        .pi_entries
        .iter()
        .find(|entry| entry.offset == workspace.view.cursor)
        .expect("cursor must land on an entry heading");
    assert_eq!(entry.kind, PiEntryKind::User);
    assert_eq!(entry.native_id.as_deref(), native_id);
    let document = &workspace.document;
    let following = document.slice(entry.offset..document.len());
    assert_eq!(
        following.lines().skip(1).find(|line| !line.is_empty()),
        Some(body)
    );
}

fn position(workspace: &Workspace) -> (DocumentId, usize, usize, bool) {
    (
        workspace.active_document_id(),
        workspace.view.cursor,
        workspace.view.top_line,
        workspace.view.pi_reading,
    )
}

#[test]
fn one_page_prompt_extremes_never_change_buffer_or_position() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("short.jsonl");
    let entries = [
        user("p1", None, "P1", 1),
        user("p2", Some("p1"), "P2", 2),
        user("p3", Some("p2"), "P3", 3),
        user("p4", Some("p3"), "P4", 4),
        json!({"type":"message", "id":"a4", "parentId":"p4",
            "message":{"role":"assistant", "content":[{"type":"text", "text":"Last reply"}], "timestamp":5}}),
    ];
    fixture(&path, &entries);
    let mut workspace = live(&path, &entries);
    assert!(keys(&mut workspace, "gg]p").is_none());
    prompt(&workspace, None, "P1");
    let oldest = position(&workspace);
    for _ in 0..2 {
        let index = work(keys(&mut workspace, "[p"));
        let leaf = start_index(&mut workspace, index, "a4");
        let read = complete_index(&mut workspace, leaf, "a4");
        finish(&mut workspace, read);
        assert_eq!(workspace.message, "No previous Pi prompt");
        assert_eq!(position(&workspace), oldest);
        assert!(!workspace.pi_history_focused());
    }
    assert!(keys(&mut workspace, "3]p").is_none());
    prompt(&workspace, None, "P4");
    let newest = position(&workspace);
    assert!(keys(&mut workspace, "]p").is_none());
    assert_eq!(workspace.message, "No next Pi prompt");
    assert_eq!(position(&workspace), newest);

    let index = work(keys(&mut workspace, " pB"));
    let leaf = start_index(&mut workspace, index, "a4");
    let read = complete_index(&mut workspace, leaf, "a4");
    finish(&mut workspace, read);
    assert_eq!(
        workspace.pi_history_page(workspace.active_document_id()),
        Some((1, 1))
    );
    assert!(keys(&mut workspace, "]p").is_none());
    prompt(&workspace, Some("p1"), "P1");
    let oldest = position(&workspace);
    assert!(keys(&mut workspace, "[p").is_none());
    assert_eq!(position(&workspace), oldest);
    assert!(keys(&mut workspace, "4]p").is_none());
    assert_eq!(position(&workspace), oldest);
    assert_eq!(workspace.message, "No next Pi prompt");
    assert!(keys(&mut workspace, "3]p").is_none());
    prompt(&workspace, Some("p4"), "P4");
    let newest = position(&workspace);
    assert!(keys(&mut workspace, "]p").is_none());
    assert_eq!(position(&workspace), newest);
}

#[test]
fn counted_motion_crosses_tool_only_pages_on_the_verified_compacted_branch() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("branch.jsonl");
    let mut entries = vec![
        user("p1", None, "Oldest", 1),
        user("p2", Some("p1"), "Preceding", 2),
    ];
    let mut parent = "p2".to_owned();
    for number in 0..(2 * PAGE_ENTRIES + 4) {
        let id = format!("tool{number}");
        entries.push(json!({"type":"message", "id":id, "parentId":parent,
            "message":{"role":"toolResult", "toolName":"read", "toolCallId":id,
            "content":[{"type":"text", "text":"Tool output"}]}}));
        parent = id;
    }
    let retained = [
        user("p3", Some(&parent), "Retained first", 3),
        user("p4", Some("compact"), "Retained last", 4),
    ];
    entries.push(retained[0].clone());
    entries.push(json!({"type":"compaction", "id":"compact", "parentId":"p3",
        "firstKeptEntryId":"p3", "summary":"Compact summary"}));
    entries.push(retained[1].clone());
    // Same exact payload/timestamp as P3, but not on the active branch.
    let mut abandoned = retained[0].clone();
    abandoned["id"] = json!("abandoned");
    abandoned["parentId"] = json!("p1");
    entries.push(abandoned);
    fixture(&path, &entries);
    let mut workspace = live(&path, &retained);
    assert!(keys(&mut workspace, "gg2]p").is_none());
    prompt(&workspace, None, "Retained last");

    let index = work(keys(&mut workspace, "2[p"));
    let leaf = start_index(&mut workspace, index, "abandoned");
    let read = complete_index(&mut workspace, leaf, "p4");
    finish(&mut workspace, read);
    assert_eq!(
        workspace.pi_history_page(workspace.active_document_id()),
        Some((3, 3))
    );
    prompt(&workspace, Some("p2"), "Preceding");
    assert!(
        workspace
            .document
            .snapshot()
            .to_string()
            .contains("Includes pre-compaction entries")
    );
    assert!(keys(&mut workspace, "[p").is_none());
    prompt(&workspace, Some("p1"), "Oldest");
    let oldest = position(&workspace);
    let read = work(keys(&mut workspace, "4]p"));
    finish(&mut workspace, read);
    assert_eq!(workspace.message, "No next Pi prompt");
    assert_eq!(position(&workspace), oldest);

    let read = work(keys(&mut workspace, "3]p"));
    finish(&mut workspace, read);
    assert_eq!(
        workspace.pi_history_page(workspace.active_document_id()),
        Some((1, 3))
    );
    prompt(&workspace, Some("p4"), "Retained last");
    let newest = position(&workspace);
    let read = work(keys(&mut workspace, "4[p"));
    finish(&mut workspace, read);
    assert_eq!(workspace.message, "No previous Pi prompt");
    assert_eq!(position(&workspace), newest);

    // Explicit paging can visit a tool-only page. A prompt motion must skip it.
    let read = work(keys(&mut workspace, " pB"));
    finish(&mut workspace, read);
    assert_eq!(
        workspace.pi_history_page(workspace.active_document_id()),
        Some((2, 3))
    );
    let read = work(keys(&mut workspace, "2]p"));
    finish(&mut workspace, read);
    prompt(&workspace, Some("p4"), "Retained last");

    let read = work(keys(&mut workspace, "3[p"));
    finish(&mut workspace, read);
    prompt(&workspace, Some("p1"), "Oldest");
    assert_eq!(
        workspace.pi_history_page(workspace.active_document_id()),
        Some((3, 3))
    );
}

#[test]
fn overlapping_suffix_on_the_same_saved_page_does_not_reverse_the_motion() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("overlap.jsonl");
    let entries = [
        user("p1", None, "First", 1),
        user("p2", Some("p1"), "Previous", 2),
        user("p3", Some("p2"), "Visible", 2),
        user("p4", Some("p3"), "Later", 3),
    ];
    fixture(&path, &entries);
    let mut workspace = live(&path, &entries[2..]);
    keys(&mut workspace, "gg]p");
    prompt(&workspace, None, "Visible");
    let index = work(keys(&mut workspace, "[p"));
    let leaf = start_index(&mut workspace, index, "p4");
    let read = complete_index(&mut workspace, leaf, "p4");
    finish(&mut workspace, read);
    prompt(&workspace, Some("p2"), "Previous");
    assert!(keys(&mut workspace, "[p").is_none());
    prompt(&workspace, Some("p1"), "First");
}

#[test]
fn unverified_anchor_suggests_explicit_browsing_without_moving() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("unknown.jsonl");
    let entries = [
        user("p1", None, "Earlier", 1),
        user("p2", Some("p1"), "Repeated", 2),
        user("p3", Some("p2"), "Repeated", 2),
    ];
    fixture(&path, &entries);
    for content in ["Repeated", "Not saved"] {
        let mut workspace = live(&path, &[user("p3", Some("p2"), content, 2)]);
        keys(&mut workspace, "gg]p");
        let origin = position(&workspace);
        let index = work(keys(&mut workspace, "[p"));
        let leaf = start_index(&mut workspace, index, "p3");
        let read = complete_index(&mut workspace, leaf, "p3");
        finish(&mut workspace, read);
        assert_eq!(workspace.message, UNKNOWN_PROMPT_ANCHOR);
        assert_eq!(position(&workspace), origin);
        assert!(!workspace.pi_history_focused());
    }
}

#[test]
fn prompt_motion_results_cannot_land_after_new_input_cancel_or_session_change() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("stale.jsonl");
    let entries = [
        user("p1", None, "Earlier", 1),
        user("p2", Some("p1"), "Visible", 2),
    ];
    fixture(&path, &entries);
    let mut workspace = live(&path, &entries[1..]);
    keys(&mut workspace, "gg]p");
    let origin = position(&workspace);

    let index = work(keys(&mut workspace, "[p"));
    let leaf = start_index(&mut workspace, index, "p2");
    let read = complete_index(&mut workspace, leaf, "p2");
    let reply = read.run();
    assert!(matches!(reply.result, Ok(Reply::Page { .. })));
    assert!(keys(&mut workspace, "jk").is_none());
    assert_eq!(position(&workspace), origin);
    assert!(workspace.finish_pi_history(reply).is_none());
    assert!(!workspace.pi_history_focused());

    let index = work(keys(&mut workspace, "[p"));
    let leaf = start_index(&mut workspace, index, "p2");
    let read = complete_index(&mut workspace, leaf, "p2");
    assert!(workspace.handle(Input::Escape).is_none());
    let reply = read.run();
    assert!(reply.result.is_err());
    assert!(workspace.finish_pi_history(reply).is_none());
    assert_eq!(position(&workspace), origin);

    let index = work(keys(&mut workspace, "[p"));
    let leaf = start_index(&mut workspace, index, "p2");
    let read = complete_index(&mut workspace, leaf, "p2");
    workspace.pi.generation += 1;
    finish(&mut workspace, read);
    assert_eq!(position(&workspace), origin);
    assert!(!workspace.pi_history_focused());
}
