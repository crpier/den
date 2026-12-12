use std::{fs, io::Write};

use serde_json::json;

use super::*;
use crate::{
    document::rendered_markdown::{PiEntryKind, render_conversation},
    editing::{
        Command, Input,
        panes::{PaneCommand, PiCommand},
    },
    workspace::{PiEvent, PiUpdate},
};

mod display;

fn fixture(path: &Path, entries: &[Value]) {
    let mut file = File::create(path).unwrap();
    writeln!(file, r#"{{"type":"session","version":3,"id":"session"}}"#).unwrap();
    for entry in entries {
        writeln!(file, "{entry}").unwrap();
    }
}

fn message(id: &str, parent: Option<&str>, content: &str) -> Value {
    json!({"type":"message", "id":id, "parentId":parent, "message":{"role":"user", "content":content}})
}

fn page_document(snapshot: Arc<Snapshot>, page: usize) -> Box<Document> {
    let Reply::Page { document, .. } =
        render_page(snapshot, page, None, &AtomicBool::new(false)).unwrap()
    else {
        panic!("expected a history page");
    };
    document
}

fn page_text(snapshot: Arc<Snapshot>, page: usize) -> String {
    page_document(snapshot, page).snapshot().to_string()
}

#[test]
fn verified_leaf_excludes_an_abandoned_physical_tail_hidden_entries_and_context_patches() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session.jsonl");
    fixture(
        &path,
        &[
            message("root", None, "Original past prompt"),
            message("keep", Some("root"), "Retained verbatim"),
            json!({"type":"compaction", "id":"compact", "parentId":"keep", "firstKeptEntryId":"keep", "summary":"Context condensed", "details":"secret compaction data", "systemMessage":{"content":"secret checkpoint"}}),
            json!({"type":"custom", "id":"private", "parentId":"compact", "data":"secret extension state"}),
            json!({"type":"custom_message", "id":"injected", "parentId":"private", "display":false, "content":"secret extension message"}),
            json!({"type":"message", "id":"system", "parentId":"injected", "message":{"role":"system", "content":"secret system prompt"}}),
            json!({"type":"context_edit", "id":"patch", "parentId":"system", "targetId":"keep", "replacement":"secret model-only replacement"}),
            message("active", Some("patch"), "Verified active prompt"),
            message("abandoned", Some("root"), "Abandoned branch prompt"),
        ],
    );
    let index = Index::read(path, &AtomicBool::new(false)).unwrap();
    assert_eq!(index.latest.as_deref(), Some("abandoned"));
    let snapshot = Arc::new(index.branch("active", &AtomicBool::new(false)).unwrap());
    assert_eq!(snapshot.pre_compaction, 1);
    let text = page_text(snapshot, 0);
    let positions: Vec<_> = [
        "Original past prompt",
        "Retained verbatim",
        "Context condensed",
        "Verified active prompt",
    ]
    .into_iter()
    .map(|message| text.find(message).unwrap())
    .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(text.contains("pre-compaction"));
    assert!(!text.contains("Abandoned"));
    assert!(!text.contains("secret"));
}

#[test]
fn pages_cover_history_beyond_rpc_and_live_byte_limits_and_reach_oldest() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("large.jsonl");
    let image = "a".repeat(17 * 1024 * 1024);
    let large_prompt = json!({"type":"message", "id":"large", "parentId":"root", "message":{
        "role":"user", "content":[{"type":"text", "text":"Big image"}, {"type":"image", "data":image}]
    }});
    let filling = "long paragraph. ".repeat(400);
    let mut entries = vec![
        message("root", None, "Reach this first prompt"),
        large_prompt,
    ];
    for index in 0..90 {
        let parent = if index == 0 {
            "large".into()
        } else {
            format!("n{}", index - 1)
        };
        entries.push(message(
            &format!("n{index}"),
            Some(&parent),
            &format!("Prompt {index}\n\n{filling}"),
        ));
    }
    fixture(&path, &entries);
    let index = Index::read(path, &AtomicBool::new(false)).unwrap();
    let snapshot = Arc::new(index.branch("n89", &AtomicBool::new(false)).unwrap());
    let mut older_entries = 0;
    let pages: Vec<_> = (0..snapshot.pages.len())
        .map(|page| {
            older_entries += snapshot.pages[page].len();
            page_text(Arc::clone(&snapshot), page)
        })
        .collect();
    assert_eq!(older_entries, entries.len());
    assert!(pages[0].contains("Prompt 89"));
    assert!(pages.last().unwrap().contains("Reach this first prompt"));
    assert!(pages.last().unwrap().contains("Oldest saved page"));
    assert!(
        pages
            .iter()
            .any(|page| page.contains("[Image omitted from saved history]"))
    );
}

#[test]
fn partial_tail_unknown_leaf_and_changed_records_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("partial.jsonl");
    let original = [message("complete", None, "Original")];
    fixture(&path, &original);
    write!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "{{\"unfinished\":"
    )
    .unwrap();
    let cancel = AtomicBool::new(false);
    let index = Index::read(path.clone(), &cancel).unwrap();
    assert_eq!(index.latest.as_deref(), Some("complete"));
    assert!(index.branch("not-saved", &cancel).is_err());
    let snapshot = Arc::new(
        Index::read(path.clone(), &cancel)
            .unwrap()
            .branch("complete", &cancel)
            .unwrap(),
    );
    fixture(&path, &[message("complete", None, "Modified")]);
    assert!(render_page(snapshot, 0, None, &cancel).is_err());
    fixture(&path, &[message("orphan", Some("missing"), "Not a root")]);
    assert!(Index::read(path, &cancel).is_err());
}

fn attached(path: &Path) -> Workspace {
    let mut workspace =
        Workspace::new(render_conversation(["# Live Pi\n\nThe reader stays here."]).unwrap());
    workspace.pi.transcript = Some(workspace.active_document_id());
    workspace.pi.directory = path.parent().map(Path::to_owned);
    workspace.pi.session_file = Some(path.to_owned());
    workspace.pi.state = State::Idle;
    workspace.layout_panes(48, 12);
    workspace
}

fn action(workspace: &mut Workspace, action: PiHistoryAction) -> Option<Effect> {
    workspace.execute(Command::Pane(PaneCommand::Pi(PiCommand::History(action))))
}

fn work(effect: Option<Effect>) -> PiHistoryRequest {
    let Some(Effect::PiHistory(request)) = effect else {
        panic!("expected history work")
    };
    request
}

#[test]
fn reading_does_not_replace_live_cursor_or_allow_edits_and_stale_replies_do_not_focus() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("read.jsonl");
    let mut entries = vec![message("root", None, "Oldest saved prompt")];
    let mut parent = "root".to_owned();
    for number in 0..PAGE_ENTRIES {
        let id = format!("p{number}");
        entries.push(message(&id, Some(&parent), "Saved prompt"));
        parent = id;
    }
    fixture(&path, &entries);
    let original_bytes = fs::read(&path).unwrap();
    let mut workspace = attached(&path);
    workspace.land_at(workspace.document.line_start(2));
    let cursor = workspace.view.cursor;
    let live = workspace.active_document_id();
    for key in [' ', 'p'] {
        assert!(workspace.handle(Input::Char(key)).is_none());
    }
    let first = work(workspace.handle(Input::Char('B')));
    let Some(PiRequest::HistoryLeaf {
        request: serial,
        since,
    }) = workspace.finish_pi_history(first.run())
    else {
        panic!("expected Pi leaf probe");
    };
    assert_eq!(since, parent);
    workspace.finish_pi(PiUpdate {
        generation: workspace.pi.generation,
        event: PiEvent::HistoryLeaf {
            request: serial,
            result: Ok(Some(parent)),
        },
    });
    let page = workspace.next_pi_history_page().unwrap();
    workspace.finish_pi_history(page.run());
    assert!(workspace.pi_history_focused());
    assert!(workspace.document.read_only_reason().is_some());
    assert!(
        workspace
            .document
            .snapshot()
            .to_string()
            .contains("Saved prompt")
    );
    let page_text = workspace.document.snapshot();
    workspace.handle(Input::Char('x'));
    assert_eq!(workspace.document.snapshot(), page_text);
    let reader = workspace.active_document_id();
    assert_eq!(
        workspace.item_label(reader).as_deref(),
        Some("Pi history · 1/2")
    );
    let older = work(action(&mut workspace, PiHistoryAction::Older));
    workspace.finish_pi_history(older.run());
    assert_eq!(workspace.active_document_id(), reader);
    assert_eq!(
        workspace.item_label(reader).as_deref(),
        Some("Pi history · 2/2")
    );
    assert!(
        workspace
            .document
            .snapshot()
            .to_string()
            .contains("Oldest saved prompt")
    );
    workspace.handle(Input::Char(':'));
    workspace.handle(Input::Paste("pihistory newer".into()));
    let newer = work(workspace.handle(Input::Enter));
    workspace.finish_pi_history(newer.run());
    assert_eq!(workspace.document.snapshot(), page_text);
    action(&mut workspace, PiHistoryAction::Live);
    assert_eq!(workspace.active_document_id(), live);
    assert_eq!(
        workspace.item_label(reader).as_deref(),
        Some("Pi history · 1/2")
    );
    assert_eq!(workspace.item_label(live), None);
    assert_eq!(workspace.view.cursor, cursor);
    assert_eq!(fs::read(path).unwrap(), original_bytes);

    let stale = work(action(&mut workspace, PiHistoryAction::Open));
    workspace.handle(Input::Escape);
    assert!(workspace.finish_pi_history(stale.run()).is_none());
    assert_eq!(workspace.active_document_id(), live);
}

fn assistant(id: &str, parent: &str, content: Value) -> Value {
    json!({"type":"message", "id":id, "parentId":parent, "message":{"role":"assistant", "content":content}})
}

fn result(id: &str, parent: &str, call_id: &str, name: &str, text: &str, error: bool) -> Value {
    json!({"type":"message", "id":id, "parentId":parent, "message":{
        "role":"toolResult", "toolName":name, "toolCallId":call_id, "isError":error,
        "content":[{"type":"text", "text":text}]
    }})
}

fn keys(workspace: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        assert!(
            workspace.handle(Input::Char(key)).is_none(),
            "unexpected effect for {key}"
        );
    }
}

fn saved_text(workspace: &Workspace) -> String {
    workspace.document.snapshot().to_string()
}

#[test]
fn saved_summary_motions_and_folds_use_only_visible_rows() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("summary.jsonl");
    let call =
        |id, name, args| json!([{"type":"toolCall", "id":id, "name":name, "arguments":args}]);
    fixture(
        &path,
        &[
            message("prompt", None, "Check both files"),
            assistant(
                "read",
                "prompt",
                call("r", "read", json!({"path":"found.txt"})),
            ),
            result("read-result", "read", "r", "read", "Contents", false),
            assistant(
                "bash",
                "read-result",
                call("b", "bash", json!({"command":"false"})),
            ),
            result(
                "bash-result",
                "bash",
                "b",
                "bash",
                "First line\n\nLast line",
                true,
            ),
            assistant(
                "reply",
                "bash-result",
                json!([
                    {"type":"thinking", "thinking":"Checking the details"},
                    {"type":"text", "text":"First answer"}
                ]),
            ),
            json!({"type":"compaction", "id":"compact", "parentId":"reply", "firstKeptEntryId":"reply", "summary":"Context condensed"}),
            message("next", Some("compact"), "Read another file"),
            assistant(
                "next-read",
                "next",
                call("n", "read", json!({"path":"other.txt"})),
            ),
            result("next-result", "next-read", "n", "read", "Contents", false),
            assistant("last", "next-result", json!("Second answer")),
        ],
    );
    let mut w = attached(&path);
    let request = work(action(&mut w, PiHistoryAction::Open));
    let Some(PiRequest::HistoryLeaf {
        request: serial, ..
    }) = w.finish_pi_history(request.run())
    else {
        panic!("expected Pi leaf probe");
    };
    w.finish_pi_history_leaf(serial, Ok(Some("last".into())));
    let page = w.next_pi_history_page().unwrap();
    assert!(w.finish_pi_history(page.run()).is_none());
    assert!(w.pi_history_focused());
    let reader = w.active_document_id();
    let enter = |w: &mut Workspace| assert!(w.handle(Input::Enter).is_none());
    let offset = |w: &Workspace, label| saved_text(w).find(label).unwrap();
    let separator_after = |w: &mut Workspace, label| {
        let line = w.document.line_of(offset(w, label)) + 1;
        assert_eq!(w.document.line(line), "");
        w.land_at(w.document.line_start(line));
        assert_eq!(w.pi_fold_key_at_caret(), None);
        let text = saved_text(w);
        keys(w, "K");
        assert_eq!(w.active_document_id(), reader);
        assert_eq!(w.message, "No link under the caret");
        enter(w);
        assert_eq!(saved_text(w), text);
    };
    separator_after(&mut w, "▸ Tool: bash");

    w.land_at(0);
    keys(&mut w, "2]a");
    keys(&mut w, " pt");
    let first = "▸ Tools · 1 command · 1 read · 1 failure";
    let second = "▸ Tools · 1 read";
    assert_eq!(w.view.cursor, offset(&w, first));
    assert_eq!(saved_text(&w).matches("━━ Pi").count(), 2);
    keys(&mut w, "gg2]t");
    assert_eq!(w.view.cursor, offset(&w, second));
    w.land_at(w.document.line_start(w.document.line_count() - 1));
    keys(&mut w, "2[t");
    assert_eq!(w.view.cursor, offset(&w, first));
    keys(&mut w, "gg]e");
    assert_eq!(w.view.cursor, offset(&w, first));
    keys(&mut w, "K");
    assert_eq!(w.active_document_id(), reader);
    assert!(w.message.contains("Enter reveals hidden calls"));
    separator_after(&mut w, first);
    separator_after(&mut w, "▸ Pi thinking");
    separator_after(&mut w, "Context condensed");

    keys(&mut w, "gg]a");
    assert_eq!(w.view.cursor, offset(&w, "━━ Pi"));
    assert!(w.view.cursor > offset(&w, first));
    keys(&mut w, "gg]t");
    enter(&mut w);
    assert_eq!(w.view.cursor, offset(&w, "▾ Tools"));
    keys(&mut w, "gg]t");
    assert_eq!(w.view.cursor, offset(&w, "▸ Read found.txt"));
    keys(&mut w, "]t");
    assert_eq!(w.view.cursor, offset(&w, "▸ Tool: bash"));
    enter(&mut w);
    let inner_line = w.document.line_of(offset(&w, "First line")) + 1;
    assert_eq!(w.document.line(inner_line), "");
    w.land_at(w.document.line_start(inner_line));
    assert!(w.pi_fold_key_at_caret().is_some());
    keys(&mut w, "K");
    assert_eq!(w.document.generated_label(), Some("Pi tool result"));
    w.handle(Input::Control('o'));
    assert_eq!(w.active_document_id(), reader);
    assert_eq!(w.cursor_line(), inner_line);
    separator_after(&mut w, "Last line");
    keys(&mut w, "gg]e");
    assert_eq!(w.view.cursor, offset(&w, "▾ Tool: bash"));
    enter(&mut w);
    keys(&mut w, "]t");
    assert_eq!(w.view.cursor, offset(&w, second));
}

#[test]
fn saved_calls_use_local_folds_navigation_inspection_and_file_references() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("calls.jsonl");
    let source = root.path().join("with spaces.rs");
    fs::write(&source, "current working source\n").unwrap();
    fixture(
        &path,
        &[
            message("prompt", None, "Original question"),
            assistant(
                "calls",
                "prompt",
                json!([
                    {"type":"thinking", "thinking":"Historical thinking text"},
                    {"type":"text", "text":"I will check the source."},
                    {"type":"toolCall", "id":"read", "name":"read", "arguments":{"path":"with spaces.rs"}},
                    {"type":"toolCall", "id":"bash", "name":"bash", "arguments":{"command":"find .", "timeout":10}},
                    {"type":"toolCall", "id":"edit", "name":"edit", "arguments":{"path":"with spaces.rs", "oldText":"old", "newText":"new"}},
                ]),
            ),
            result(
                "read-result",
                "calls",
                "read",
                "read",
                "**literal recorded error**",
                true,
            ),
            result(
                "bash-result",
                "read-result",
                "bash",
                "bash",
                "Historical command output",
                false,
            ),
            assistant(
                "reply",
                "bash-result",
                json!([
                    {"type":"text", "text":"Actual final reply"},
                    {"type":"toolCall", "id":"read", "name":"read", "arguments":{"path":"other.rs"}},
                ]),
            ),
            result(
                "later-result",
                "reply",
                "read",
                "read",
                "Later round output",
                false,
            ),
        ],
    );
    let mut workspace = attached(&path);
    let live = workspace.active_document_id();
    let live_text = saved_text(&workspace);
    let first = work(action(&mut workspace, PiHistoryAction::Open));
    let Some(PiRequest::HistoryLeaf {
        request: serial, ..
    }) = workspace.finish_pi_history(first.run())
    else {
        panic!("expected Pi leaf probe");
    };
    workspace.finish_pi_history_leaf(serial, Ok(Some("later-result".into())));
    let page = workspace.next_pi_history_page().unwrap();
    assert!(workspace.finish_pi_history(page.run()).is_none());
    let reader = workspace.active_document_id();
    let collapsed = saved_text(&workspace);
    for header in [
        "▸ Read with spaces.rs · error",
        "▸ Tool: bash · finished",
        "▸ Edit with spaces.rs · called",
        "▸ Read other.rs · finished",
    ] {
        assert!(
            collapsed.contains(header),
            "missing {header} in {collapsed}"
        );
    }
    for body in [
        "Historical thinking text",
        "literal recorded error",
        "Historical command output",
        "Later round output",
    ] {
        assert!(
            !collapsed.contains(body),
            "unexpected expanded content: {body}"
        );
    }
    assert!(collapsed.contains("Actual final reply"));

    keys(&mut workspace, "]p");
    assert_eq!(workspace.view.cursor, collapsed.find("━━ You").unwrap());
    keys(&mut workspace, "]a");
    assert_eq!(workspace.view.cursor, collapsed.find("━━ Pi").unwrap());
    keys(&mut workspace, "]t");
    let tool = workspace.view.cursor;
    assert_eq!(tool, collapsed.find("▸ Read").unwrap());
    assert!(workspace.handle(Input::Enter).is_none());
    assert_eq!(workspace.active_document_id(), reader);
    assert!(saved_text(&workspace).contains("▾ Read with spaces.rs · error"));
    assert!(saved_text(&workspace).contains("**literal recorded error**"));
    assert_eq!(workspace.view.cursor, tool);
    assert!(workspace.handle(Input::Enter).is_none());
    assert_eq!(saved_text(&workspace), collapsed);

    workspace.land_at(0);
    keys(&mut workspace, "]e");
    assert_eq!(workspace.view.cursor, tool);
    keys(&mut workspace, "K");
    assert!(workspace.document.read_only_reason().is_some());
    assert!(saved_text(&workspace).contains("**literal recorded error**"));
    workspace.handle(Input::Control('o'));
    assert_eq!(workspace.active_document_id(), reader);
    assert_eq!(workspace.view.cursor, tool);

    keys(&mut workspace, "g");
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('f')) else {
        panic!("gf did not open the saved call's path");
    };
    workspace.finish_open(request.read(None));
    assert_eq!(workspace.document.path(), Some(source.as_path()));
    assert!(saved_text(&workspace).contains("current working source"));
    assert!(workspace.focus_buffer_window(reader));
    assert_eq!(workspace.active_document_id(), reader);
    assert_eq!(workspace.view.cursor, tool);

    let thinking = collapsed.find("▸ Pi thinking").unwrap();
    workspace.land_at(thinking);
    assert!(workspace.handle(Input::Enter).is_none());
    assert!(saved_text(&workspace).contains("Historical thinking text"));
    assert!(workspace.handle(Input::Enter).is_none());
    keys(&mut workspace, " pT");
    assert!(saved_text(&workspace).contains("Historical thinking text"));
    keys(&mut workspace, " pT");
    assert_eq!(saved_text(&workspace), collapsed);
    keys(&mut workspace, " pt");
    assert!(saved_text(&workspace).contains("▸ Tools"));
    keys(&mut workspace, " pt");
    assert!(saved_text(&workspace).contains("Historical command output"));
    keys(&mut workspace, " pt");
    assert_eq!(saved_text(&workspace), collapsed);
    workspace.land_at(collapsed.find("Saved snapshot").unwrap());
    assert!(workspace.handle(Input::Enter).is_none());
    assert_eq!(saved_text(&workspace), collapsed);

    assert!(action(&mut workspace, PiHistoryAction::Live).is_none());
    assert_eq!(workspace.active_document_id(), live);
    assert_eq!(saved_text(&workspace), live_text);
    assert!(matches!(
        workspace.change_pi_tools(None),
        Some(Effect::Pi(PiRequest::Tools(None)))
    ));
}

#[test]
fn tool_round_crossing_two_page_boundaries_keeps_calls_and_recorded_results() {
    const CALLS: usize = PAGE_ENTRIES * 2;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("split.jsonl");
    let calls = (0..CALLS).map(|number| json!({
        "type":"toolCall", "id":format!("tool-{number}"), "name":"read", "arguments":{"path":format!("file-{number}.rs")}
    })).collect();
    let mut entries = vec![
        message("prompt", None, "Before the tools"),
        assistant("calls", "prompt", Value::Array(calls)),
    ];
    let mut parent = "calls".to_owned();
    for number in 0..CALLS {
        let id = format!("result-{number}");
        entries.push(result(
            &id,
            &parent,
            &format!("tool-{number}"),
            "read",
            &format!("output for {number}"),
            number == CALLS - 1,
        ));
        parent = id;
    }
    entries.push(assistant("reply", &parent, json!("After the tools")));
    fixture(&path, &entries);
    let snapshot = Arc::new(
        Index::read(path, &AtomicBool::new(false))
            .unwrap()
            .branch("reply", &AtomicBool::new(false))
            .unwrap(),
    );
    assert_eq!(snapshot.pages.len(), 3);
    let oldest = page_document(Arc::clone(&snapshot), 2);
    assert!(oldest.snapshot().to_string().contains("Before the tools"));
    let older = oldest.rendered_markdown().unwrap();
    assert_eq!(older.pi_details.len(), CALLS);
    for number in 0..CALLS {
        let name = format!("file-{number}.rs");
        let detail = older
            .pi_details
            .values()
            .find(|detail| detail.path.as_deref() == Some(&name))
            .unwrap();
        assert_eq!(
            detail.result.as_ref().unwrap().text.as_ref(),
            format!("output for {number}")
        );
    }
    for page in [0, 1] {
        let document = page_document(Arc::clone(&snapshot), page);
        let text = document.snapshot().to_string();
        assert!(!text.contains("Before the tools"));
        assert_eq!(text.contains("After the tools"), page == 0);
        let rendered = document.rendered_markdown().unwrap();
        for entry in &rendered.pi_entries {
            if entry.kind == PiEntryKind::Tool {
                let number = entry
                    .native_id
                    .as_deref()
                    .unwrap()
                    .strip_prefix("result-")
                    .unwrap();
                let detail = &rendered.pi_details[&entry.key];
                assert_eq!(detail.path.as_deref().unwrap(), format!("file-{number}.rs"));
                assert_eq!(
                    detail.result.as_ref().unwrap().text.as_ref(),
                    format!("output for {number}")
                );
            }
        }
        let expected = snapshot.pages[page].len() - usize::from(page == 0);
        assert_eq!(rendered.pi_details.len(), expected);
        assert_eq!(text.matches("▸ Read").count(), expected);
        assert_eq!(text.matches("Call on older page").count(), expected);
        assert!(!text.contains("output for"));
    }
}

#[test]
fn literal_fallback_keeps_saved_messages_folds_result_details_and_anchors() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("literal.jsonl");
    let wide_table = format!(
        "| {} | b |\n|---|---|\n{}",
        "a".repeat(16_384),
        "| x | y |\n".repeat(150)
    );
    fixture(
        &path,
        &[
            message("prompt", None, &wide_table),
            assistant(
                "call",
                "prompt",
                json!([
                    {"type":"text", "text":"Later assistant text"},
                    {"type":"toolCall", "id":"tool", "name":"read", "arguments":{"path":"saved.rs"}},
                ]),
            ),
            result("result", "call", "tool", "read", "saved output", false),
        ],
    );
    let snapshot = Arc::new(
        Index::read(path, &AtomicBool::new(false))
            .unwrap()
            .branch("result", &AtomicBool::new(false))
            .unwrap(),
    );
    let layout = snapshot.layout(0);
    let Reply::Page {
        document,
        mut transcript,
        ..
    } = render_page(snapshot, 0, None, &AtomicBool::new(false)).unwrap()
    else {
        panic!("expected a history page");
    };
    let text = document.snapshot().to_string();
    assert!(text.contains("Showing plain text"));
    assert!(text.contains("|---|---|"));
    assert!(text.contains("Later assistant text"));
    assert!(!text.contains("saved output"));
    let rendered = document.rendered_markdown().unwrap();
    let kinds: Vec<_> = rendered.pi_entries.iter().map(|entry| entry.kind).collect();
    assert_eq!(
        kinds,
        [PiEntryKind::User, PiEntryKind::Assistant, PiEntryKind::Tool]
    );
    let key = rendered.pi_folds[0].1;
    let opened = transcript
        .change_saved_display(&layout, SavedDisplay::Tools(Some(key)))
        .unwrap();
    assert!(opened.snapshot().to_string().contains("saved output"));
}
