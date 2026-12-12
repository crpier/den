use super::*;
use crate::document::{
    Document,
    rendered_markdown::{Mark, PiBlock, PiEntryKind, PiTone},
};
use serde_json::json;

fn text(transcript: &Transcript) -> String {
    transcript.render(false).unwrap().snapshot().to_string()
}

fn entry(document: &Document, kind: PiEntryKind) -> u64 {
    document
        .rendered_markdown()
        .unwrap()
        .pi_entries
        .iter()
        .find(|entry| entry.kind == kind)
        .unwrap()
        .key
}

fn folds(document: &Document) -> impl Iterator<Item = u64> + '_ {
    document
        .rendered_markdown()
        .unwrap()
        .pi_folds
        .iter()
        .map(|&(_, key)| key)
}

fn send(transcript: &mut Transcript, message: Value) {
    transcript.observe(&json!({"type":"message_end", "message":message}));
}

#[test]
fn empty_transcript_shows_only_its_title() {
    assert_eq!(text(&Transcript::default()), "Pi");
}

#[test]
fn every_tool_starts_closed_and_summary_only_reveals_individual_folds() {
    let mut t = Transcript::default();
    t.load(&json!([
        {"role":"user","content":"first question"},
        {"role":"assistant","content":[
            {"type":"toolCall","id":"b","name":"bash","arguments":{"command":"echo hello\necho later","timeout":8}},
            {"type":"toolCall","id":"r","name":"read","arguments":{"path":"Cargo.toml","offset":2,"limit":3}}
        ]},
        {"role":"toolResult","toolCallId":"r","toolName":"read","content":"recorded contents","isError":false},
        {"role":"toolResult","toolCallId":"b","toolName":"bash","content":"first line\n\nsecond line","isError":false},
        {"role":"assistant","content":"first answer"},
        {"role":"user","content":"second question"},
        {"role":"toolResult","toolCallId":"unpaired","toolName":"grep","content":"result","isError":true},
        {"role":"assistant","content":"second answer"}
    ])).unwrap();
    let collapsed = text(&t);
    assert_eq!(collapsed.matches("Tool: bash").count(), 1);
    assert!(collapsed.contains("▸ Read Cargo.toml · finished · offset 2 · limit 3"));
    assert!(collapsed.contains("▸ Tool: grep · error"));
    assert!(collapsed.contains("echo hello…") && !collapsed.contains("echo later"));
    assert!(!collapsed.contains("recorded contents"));
    t.change_tools(None);
    let doc = t.render(false).unwrap();
    let summaries: Vec<_> = folds(&doc).collect();
    let first = doc.rendered_markdown().unwrap().pi_folds[0].0;
    assert_eq!(doc.line_start(doc.line_of(first)), first);
    assert_eq!(summaries.len(), 2);
    let summary = text(&t);
    assert!(summary.contains("Tools · 1 command · 1 read"));
    assert!(summary.contains("Tools · 1 other action · 1 failure"));
    assert!(!summary.contains("echo hello"));
    assert!(summary.contains("first answer") && summary.contains("second answer"));
    t.change_tools(Some(summaries[0]));
    let doc = t.render(false).unwrap();
    let keys: Vec<_> = folds(&doc).collect();
    assert_eq!(keys.len(), 4);
    t.change_tools(Some(keys[1]));
    let expanded = text(&t);
    assert!(expanded.contains("Timeout: 8s") && expanded.contains("echo hello\necho later"));
    assert!(expanded.contains("first line\n\nsecond line"));
    assert!(!expanded.contains("recorded contents"));
    t.change_tools(Some(keys[2]));
    assert!(text(&t).contains("recorded contents"));
    t.change_tools(Some(keys[1]));
    assert!(!text(&t).contains("second line"));
    t.change_tools(None);
    assert!(text(&t).contains("second line") && text(&t).contains("recorded contents"));
    t.change_tools(None);
    assert_eq!(collapsed, text(&t));
}

#[test]
fn live_tool_updates_replace_partial_and_keep_key_through_final_and_recorded_results() {
    let mut t = Transcript::default();
    send(
        &mut t,
        json!({"role":"assistant", "content":[{"type":"toolCall", "id":"r", "name":"read", "arguments":{"path":"dir/file.rs"}}]}),
    );
    let key = entry(&t.render(true).unwrap(), PiEntryKind::Tool);
    t.observe(&json!({"type":"tool_execution_start", "toolCallId":"r", "toolName":"read", "args":{"path":"dir/file.rs"}}));
    for update in ["stale prefix", "literal `second`\n\nline"] {
        t.observe(&json!({"type":"tool_execution_update", "toolCallId":"r", "toolName":"read", "partialResult":{"content":[{"type":"text", "text":update}]}}));
    }
    let doc = t.render(true).unwrap();
    assert_eq!(entry(&doc, PiEntryKind::Tool), key);
    assert!(text(&t).contains("▸ Read dir/file.rs · running"));
    assert!(!text(&t).contains("literal"));
    assert!(
        doc.rendered_markdown().unwrap().pi_details[&key]
            .result
            .as_ref()
            .unwrap()
            .partial
    );
    t.change_tools(Some(key));
    let expanded = text(&t);
    assert!(expanded.contains("Live output\nliteral `second`\n\nline"));
    assert!(!expanded.contains("stale prefix"));
    t.observe(&json!({"type":"tool_execution_end", "toolCallId":"r", "toolName":"read", "isError":true, "result":{"content":[{"type":"text", "text":"read failed"}]}}));
    let doc = t.render(true).unwrap();
    assert_eq!(entry(&doc, PiEntryKind::Error), key);
    assert!(
        doc.snapshot()
            .to_string()
            .contains("▾ Read dir/file.rs · error\nError output\nread failed")
    );
    send(
        &mut t,
        json!({"role":"toolResult", "toolCallId":"r", "toolName":"read", "isError":true, "content":"recorded error"}),
    );
    t.settled();
    let doc = t.render(false).unwrap();
    assert_eq!(entry(&doc, PiEntryKind::Error), key);
    assert_eq!(
        doc.snapshot()
            .to_string()
            .matches("Read dir/file.rs")
            .count(),
        1
    );
    assert!(doc.snapshot().to_string().contains("recorded error"));
    assert!(!doc.snapshot().to_string().contains("read failed"));
}

#[test]
fn failing_without_a_result_keeps_only_the_available_partial_output() {
    let mut t = Transcript::default();
    let start = json!({"type":"tool_execution_start", "toolName":"bash", "toolCallId":"b", "args":{"command":"false"}});
    t.observe(&start);
    let key = entry(&t.render(true).unwrap(), PiEntryKind::Tool);
    t.observe(&json!({"type":"tool_execution_update", "toolCallId":"b", "partialResult":{"content":"available partial"}}));
    t.observe(&json!({"type":"tool_execution_update", "toolCallId":"b", "partialResult":{}}));
    t.observe(&json!({"type":"tool_execution_end", "toolCallId":"b", "isError":true}));
    t.observe(&json!({"type":"tool_execution_update", "toolCallId":"b", "partialResult":{"content":"late update"}}));
    let closed = t.render(false).unwrap();
    assert!(
        closed
            .snapshot()
            .to_string()
            .contains("▸ Tool: bash · error")
    );
    let result = closed.rendered_markdown().unwrap().pi_details[&key]
        .result
        .as_ref()
        .unwrap();
    assert_eq!(&*result.text, "available partial");
    assert!(result.partial && result.error);
    assert!(result.notices().any(|notice| notice.contains("Partial")));
    t.change_tools(Some(key));
    assert!(text(&t).contains("available partial"));
}

#[test]
fn standalone_execution_keeps_arguments_when_saved_result_arrives() {
    let mut t = Transcript::default();
    t.observe(&json!({"type":"tool_execution_start", "toolCallId":"b", "toolName":"bash", "args":{"command":"true"}}));
    let key = entry(&t.render(true).unwrap(), PiEntryKind::Tool);
    t.change_tools(Some(key));
    t.observe(&json!({"type":"tool_execution_end", "toolCallId":"b", "toolName":"bash", "isError":false, "result":{"content":[]}}));
    send(
        &mut t,
        json!({"role":"toolResult", "toolCallId":"b", "toolName":"bash", "isError":false, "content":[]}),
    );
    let doc = t.render(false).unwrap();
    assert_eq!(entry(&doc, PiEntryKind::Tool), key);
    assert!(
        doc.snapshot()
            .to_string()
            .contains("Command\ntrue\nReported output\n(empty)")
    );
}

#[test]
fn write_read_edit_and_generic_output_have_literal_content_and_semantic_accents() {
    let mut t = Transcript::default();
    t.load(&json!([
        {"role":"assistant", "content":[
            {"type":"toolCall", "id":"w", "name":"write", "arguments":{"path":"main.rs", "content":"fn main() {}\n"}},
            {"type":"toolCall", "id":"r", "name":"read", "arguments":{"path":"main.rs"}},
            {"type":"toolCall", "id":"e", "name":"edit", "arguments":{"path":"main.rs", "edits":[{"oldText":"old", "newText":"new"}]}},
            {"type":"toolCall", "id":"x", "name":"fetch", "arguments":{"value":"**literal**"}}
        ]},
        {"role":"toolResult", "toolCallId":"r", "toolName":"read", "content":"fn shown() {}\n"},
        {"role":"toolResult", "toolCallId":"w", "toolName":"write", "content":"Wrote 13 bytes"},
        {"role":"toolResult", "toolCallId":"e", "toolName":"edit", "details":{"diff":"-1 actual old\n+1 actual new"}, "content":"Applied"},
        {"role":"toolResult", "toolCallId":"x", "toolName":"fetch", "content":"  # still literal\n\n```"}
    ])).unwrap();
    let doc = t.render(false).unwrap();
    let keys: Vec<_> = folds(&doc).collect();
    assert_eq!(keys.len(), 4);
    for key in keys {
        t.change_tools(Some(key));
    }
    let doc = t.render(false).unwrap();
    let md = doc.rendered_markdown().unwrap();
    let rendered = doc.snapshot().to_string();
    assert!(rendered.contains("Requested contents\nfn main() {}"));
    assert!(rendered.contains("Reported output\nfn shown() {}"));
    assert!(rendered.contains("# still literal\n\n```"));
    assert!(!rendered.contains("Requested replacements"));
    for (needle, tone) in [
        ("main.rs", PiTone::Path),
        ("-1 actual old", PiTone::Deletion),
        ("+1 actual new", PiTone::Addition),
        ("finished", PiTone::Success),
    ] {
        assert_eq!(md.pi_tone_at(rendered.find(needle).unwrap()), tone);
    }
    assert!(
        md.fences
            .iter()
            .any(|fence| fence.range.contains(&rendered.find("fn shown").unwrap()))
    );
    assert!(md.verbatim_at(rendered.find("# still literal").unwrap()));
    let edit = md
        .pi_entries
        .iter()
        .filter(|entry| entry.kind == PiEntryKind::Tool)
        .nth(2)
        .unwrap();
    let diff = md.pi_details[&edit.key].diff.as_ref().unwrap();
    assert_eq!(&*diff.text, "-1 actual old\n+1 actual new");
    assert!(!diff.clipped);
}

#[test]
fn closed_live_summary_keeps_meaningful_rows_and_omits_empty_reply_stops() {
    let mut t = Transcript::default();
    send(&mut t, json!({"role":"user", "content":"Check both files"}));
    for (id, failed) in [("ok", false), ("missing", true)] {
        send(
            &mut t,
            json!({"role":"assistant", "content":[
                {"type":"text", "text":" \n "},
                {"type":"toolCall", "id":id, "name":"read", "arguments":{"path":id}}
            ]}),
        );
        send(
            &mut t,
            json!({"role":"toolResult", "toolName":"read", "toolCallId":id, "isError":failed, "content":"Recorded text"}),
        );
    }
    send(
        &mut t,
        json!({"role":"assistant", "errorMessage":"Retrying the answer"}),
    );
    send(
        &mut t,
        json!({"role":"assistant", "content":[
            {"type":"thinking", "thinking":"Checking the details"},
            {"type":"text", "text":"One file exists."}
        ]}),
    );
    t.turn_stats(None, "*Turn metrics*".into());
    let collapsed = t.render(false).unwrap();
    let replies = |doc: &Document| {
        doc.rendered_markdown()
            .unwrap()
            .pi_entries
            .iter()
            .filter(|entry| entry.kind == PiEntryKind::Assistant)
            .map(|entry| entry.key)
            .collect::<Vec<_>>()
    };
    let ordinary_replies = replies(&collapsed);
    assert_eq!(ordinary_replies.len(), 4);

    t.change_tools(None);
    let doc = t.render(false).unwrap();
    let snapshot = doc.snapshot().to_string();
    let expected_rows = [
        "▸ Tools · 2 reads · 1 failure",
        "Pi error\nRetrying the answer",
        "━━ Pi",
        "▸ Pi thinking",
        "One file exists.",
        "Turn metrics",
    ];
    let offsets = expected_rows.map(|row| snapshot.find(row).unwrap());
    assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(snapshot.matches("━━ Pi").count(), 1);
    assert_eq!(replies(&doc), ordinary_replies[3..]);
    let reader = doc.rendered_markdown().unwrap();
    for &key in &ordinary_replies[..3] {
        assert_eq!(reader.pi_summary_for_hidden_message(key), Some(offsets[0]));
    }
    let summary = entry(&doc, PiEntryKind::Tool);
    assert_eq!(entry(&doc, PiEntryKind::Error), summary);
    t.toggle_thinking();
    assert!(text(&t).contains("▾ Pi thinking\n\nChecking the details"));
    assert_eq!(replies(&t.render(false).unwrap()), ordinary_replies[3..]);

    t.change_tools(Some(summary));
    let doc = t.render(false).unwrap();
    let snapshot = doc.snapshot().to_string();
    assert!(snapshot.contains("▾ Tools · 2 reads · 1 failure"));
    assert!(snapshot.contains("▸ Read ok · finished"));
    assert!(snapshot.contains("▸ Read missing · error"));
    assert_eq!(replies(&doc), ordinary_replies);
    let stops: Vec<_> = doc
        .rendered_markdown()
        .unwrap()
        .pi_entries
        .iter()
        .filter(|entry| entry.kind == PiEntryKind::Tool)
        .map(|entry| entry.key)
        .collect();
    assert_eq!(stops.len(), 2);
    assert!(!stops.contains(&summary));

    send(&mut t, json!({"role":"user", "content":"Read one more"}));
    t.observe(&json!({"type":"message_start", "message":{"role":"assistant", "content":[]}}));
    t.observe(&json!({"type":"tool_execution_start", "toolName":"read", "toolCallId":"running", "args":{"path":"another.txt"}}));
    let streaming = t.render(true).unwrap();
    assert!(
        streaming
            .snapshot()
            .to_string()
            .contains("▸ Tools · 1 read · 1 running")
    );
    assert_eq!(replies(&streaming), ordinary_replies);
}

#[test]
fn a_closed_turn_summary_still_has_an_error_stop() {
    let mut t = Transcript::default();
    send(
        &mut t,
        json!({"role":"toolResult", "toolName":"read", "toolCallId":"r", "isError":true, "content":"not found"}),
    );
    t.change_tools(None);
    let doc = t.render(false).unwrap();
    let summary = folds(&doc).next().unwrap();
    assert_eq!(entry(&doc, PiEntryKind::Error), summary);
    t.change_tools(Some(summary));
    let doc = t.render(false).unwrap();
    let tool = entry(&doc, PiEntryKind::Error);
    assert_ne!(summary, tool);
    assert!(doc.snapshot().to_string().contains("▸ Read · error"));
    t.change_tools(Some(tool));
    assert!(text(&t).contains("not found"));
}

#[test]
fn failed_edit_only_labels_supplied_arguments_as_requested() {
    let mut t = Transcript::default();
    t.load(&json!([
        {"role":"assistant", "content":[{"type":"toolCall", "id":"e", "name":"edit", "arguments":{"path":"main.rs", "oldText":"old", "newText":"new"}}]},
        {"role":"toolResult", "toolCallId":"e", "toolName":"edit", "isError":true, "content":"No match"}
    ])).unwrap();
    let key = entry(&t.render(false).unwrap(), PiEntryKind::Tool);
    t.change_tools(Some(key));
    let output = text(&t);
    assert!(output.contains("Requested replacements\n- old\n+ new\nError output\nNo match"));
    assert!(!output.contains("Reported diff"));
}

#[test]
fn bounded_results_are_available_without_expanding_and_distinguish_source_clipping() {
    let mut t = Transcript::default();
    let output = "日".repeat(MAX_MESSAGE);
    t.load(&json!([
        {"role":"assistant", "content":[{"type":"toolCall", "id":"b", "name":"bash", "arguments":{"command":"printf"}}]},
        {"role":"toolResult", "toolCallId":"b", "toolName":"bash", "content":[{"type":"text", "text":output}, {"type":"image","data":"ignored"}], "details":{"truncation":{"truncated":true}}}
    ])).unwrap();
    let doc = t.render(false).unwrap();
    let key = entry(&doc, PiEntryKind::Tool);
    let result = doc.rendered_markdown().unwrap().pi_details[&key]
        .result
        .as_ref()
        .unwrap();
    assert_eq!(&*result.text, clipped(&output, MAX_MESSAGE));
    assert!(result.den_clipped && result.pi_clipped && result.non_text && !result.partial);
    assert_eq!(result.notices().count(), 3);
    assert!(!doc.snapshot().to_string().contains('日'));
    t.change_tools(Some(key));
    let expanded = text(&t);
    assert!(expanded.contains("Inline preview clipped"));
    assert!(
        expanded.contains("Pi clipped this result") && expanded.contains("Result clipped by Den")
    );
    assert!(expanded.matches('日').count() < result.text.len() / 3);
}

#[test]
fn live_thinking_has_its_own_fold_and_keeps_the_reply_and_continuation_keys() {
    let mut t = Transcript::default();
    send(&mut t, json!({"role":"user", "content":"question"}));
    t.observe(&json!({"type":"message_start", "message":{"role":"assistant", "content":[]}}));
    let opening = t.render(true).unwrap();
    let key = entry(&opening, PiEntryKind::Assistant);
    let text = opening.snapshot().to_string();
    let md = opening.rendered_markdown().unwrap();
    for (heading, mark) in [("━━ You", Mark::PiUser), ("━━ Pi", Mark::PiAssistant)] {
        assert_ne!(md.marks_at(text.find(heading).unwrap()) & mark as u8, 0);
    }
    assert_eq!(md.marks_at(text.find("question").unwrap()), 0);
    for (kind, index, value) in [
        ("thinking_delta", 0, "private workspace thought"),
        ("text_delta", 1, "first"),
        ("text_delta", 1, " + middle"),
    ] {
        t.observe(&json!({"type":"message_update", "assistantMessageEvent":{"type":kind, "contentIndex":index, "delta":value}}));
    }
    let active = t.render(true).unwrap();
    let thinking = folds(&active).next().unwrap();
    assert!(active.snapshot().to_string().contains("▸ Pi thinking"));
    assert!(
        !active
            .snapshot()
            .to_string()
            .contains("private workspace thought")
    );
    assert!(active.snapshot().to_string().contains("first + middle"));
    t.change_tools(Some(thinking));
    assert!(self::text(&t).contains("private workspace thought"));
    t.change_tools(None);
    assert!(self::text(&t).contains("private workspace thought"));
    send(
        &mut t,
        json!({"role":"assistant", "content":[
            {"type":"thinking", "thinking":"final thought"}, {"type":"text", "text":"final answer"}
        ]}),
    );
    t.settled();
    let final_doc = t.render(false).unwrap();
    let final_text = final_doc.snapshot().to_string();
    assert_eq!(entry(&final_doc, PiEntryKind::Assistant), key);
    assert_eq!(folds(&final_doc).next(), Some(thinking));
    assert!(
        final_doc
            .rendered_markdown()
            .unwrap()
            .pi_blocks
            .iter()
            .any(|&(_, block)| block == PiBlock::Body(key, 1))
    );
    assert!(final_text.contains("final answer") && final_text.contains("final thought"));
    assert!(!final_text.contains("middle"));
    t.toggle_thinking();
    assert!(self::text(&t).contains("final thought"));
    t.toggle_thinking();
    assert!(!self::text(&t).contains("final thought"));
}

#[test]
fn compaction_is_folded_and_only_reports_counts_that_pi_supplied() {
    let mut t = Transcript::default();
    t.compaction_failed("provider rejected compaction");
    let doc = t.render(false).unwrap();
    let snapshot = doc.snapshot().to_string();
    assert_eq!(
        snapshot
            .matches("Compaction: provider rejected compaction")
            .count(),
        1
    );
    assert!(!snapshot.contains("Compaction failed"));
    assert!(folds(&doc).next().is_none());
    assert_ne!(entry(&doc, PiEntryKind::Error), 0);
    t.observe(&json!({"type":"compaction_end", "result":{"tokensBefore":44100, "estimatedTokensAfter":8200, "summary":"Prior work summary"}}));
    assert!(text(&t).contains("▸ Compaction · 44100 tokens before · ≈8200 after"));
    assert!(!text(&t).contains("Prior work summary"));
    let key = folds(&t.render(false).unwrap()).next().unwrap();
    t.change_tools(Some(key));
    assert!(text(&t).contains("Prior work summary"));
    t.change_tools(None);
    assert!(text(&t).contains("Prior work summary"));
    t.change_tools(Some(key));
    assert!(!text(&t).contains("Prior work summary"));
}

#[test]
fn active_path_history_preserves_known_entry_keys_and_keeps_precompaction_messages() {
    let mut t = Transcript::default();
    let reply =
        json!({"role":"assistant", "timestamp":17, "content":"reply", "errorMessage":"stopped"});
    send(&mut t, reply.clone());
    let doc = t.render(false).unwrap();
    let reply_key = entry(&doc, PiEntryKind::Assistant);
    let error = entry(&doc, PiEntryKind::Error);
    t.load_entries([
        json!({"type":"message", "id":"prompt", "message":{"role":"user", "timestamp":12, "content":"pre-compaction request"}}),
        json!({"type":"compaction", "id":"fold", "tokensBefore":42, "summary":"compaction summary"}),
        json!({"type":"message", "id":"reply", "message":reply}),
    ].into_iter().enumerate().map(Ok)).unwrap();
    let doc = t.render(false).unwrap();
    assert_eq!(entry(&doc, PiEntryKind::Assistant), reply_key);
    assert_eq!(entry(&doc, PiEntryKind::Error), error);
    assert!(
        doc.snapshot()
            .to_string()
            .contains("pre-compaction request")
    );
    assert!(
        doc.snapshot()
            .to_string()
            .contains("▾ Compaction · 42 tokens before")
    );
    assert!(!doc.snapshot().to_string().contains("≈"));
    let entries = &doc.rendered_markdown().unwrap().pi_entries;
    let ids: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry.native_id.as_deref())
        .collect();
    assert_eq!(ids, ["prompt", "fold", "reply", "reply"]);
}

#[test]
fn history_is_bounded_and_clipping_respects_utf8() {
    let mut t = Transcript::default();
    let body = "日".repeat(MAX_MESSAGE / 2);
    let messages = vec![json!({"role":"assistant", "content":body}); 8];
    t.load(&json!(messages)).unwrap();
    let rendered = text(&t);
    assert!(rendered.contains("Older messages omitted"));
    assert!(rendered.contains("Message truncated in Den"));
    assert!(t.bytes <= MAX_HISTORY);
}

#[test]
fn markdown_projection_failure_does_not_hide_later_activity() {
    let mut t = Transcript::default();
    let body = format!(
        "| {} | b |\n|---|---|\n{}",
        "a".repeat(16_384),
        "| x | y |\n".repeat(150)
    );
    t.load(&json!([{"role":"assistant", "content":body}]))
        .unwrap();
    assert!(text(&t).contains("Markdown exceeded"));
    t.observe(&json!({"type":"message_update", "assistantMessageEvent":{"type":"text_delta", "contentIndex":0, "delta":"new reply"}}));
    let live = text(&t);
    assert!(live.contains("new reply") && live.contains("Markdown exceeded"));
}
