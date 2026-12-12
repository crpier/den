use super::*;
use crate::{
    document::rendered_markdown::{
        PiFragment, PiSection, PiToolDiff, PiToolResult, render_pi_transcript,
    },
    editing::Input,
    terminal_ui::render_with_theme,
    theme::Theme,
    workspace::{PickerPreview, SearchWorker},
};
use ratatui::{Terminal, backend::TestBackend, style::Color};

fn message(key: u64, kind: PiEntryKind, body: &str) -> PiSection<'_> {
    let mut row = PiSection {
        block: Some(PiBlock::Message(key)),
        entries: vec![(key, kind, None)],
        ..PiSection::default()
    };
    row.line(
        if kind == PiEntryKind::User {
            "━━ You"
        } else {
            "━━ Pi"
        },
        PiTone::Plain,
    );
    row.line(body, PiTone::Plain);
    row
}

fn tool(detail: bool, output: &str) -> PiSection<'_> {
    let mut row = PiSection {
        block: Some(PiBlock::Tool {
            key: 12,
            turn: 1,
            foldable: true,
        }),
        entries: vec![
            (12, PiEntryKind::Tool, None),
            (12, PiEntryKind::Error, None),
        ],
        detail: Some(PiToolDetail {
            path: None,
            result: Some(PiToolResult {
                text: output.into(),
                partial: true,
                error: true,
                den_clipped: true,
                pi_clipped: true,
                non_text: true,
            }),
            diff: None,
        }),
        ..PiSection::default()
    };
    row.line("▸ Tool: sample · error", PiTone::Trouble);
    if detail {
        row.line("Inline detail", PiTone::Plain);
    }
    row
}

fn fixture(detail: bool, streaming: &str, output: &str) -> Document {
    render_pi_transcript(
        [
            message(1, PiEntryKind::User, "Check the first exchange"),
            tool(detail, output),
            message(2, PiEntryKind::Assistant, "Found the syntax boundary"),
            message(3, PiEntryKind::User, "Explain the second exchange"),
            message(4, PiEntryKind::Assistant, streaming),
        ],
        0,
    )
    .unwrap()
}

fn workspace(doc: Document) -> Workspace {
    let mut w = Workspace::new(doc);
    w.layout_panes(52, 18);
    w.pi.transcript = Some(w.active_document_id());
    w.pi.state = State::Running;
    w
}

fn input(w: &mut Workspace, key: Input) {
    let mut effect = w.handle(key);
    while let Some(pending) = effect {
        effect = match pending {
            Effect::Picker(request) => w.finish_picker(request.run()),
            Effect::Search(request) => w
                .finish_search(SearchWorker::default().run(request))
                .map(Effect::Search),
            _ => panic!("reading must not send a Pi request"),
        };
    }
}

fn keys(w: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        input(w, Input::Char(key));
    }
}

fn header(w: &Workspace, key: u64) -> usize {
    w.document
        .rendered_markdown()
        .unwrap()
        .pi_entries
        .iter()
        .find(|row| row.key == key)
        .unwrap()
        .offset
}

#[test]
fn local_motions_use_counts_error_rows_and_jumplist_and_stop_following() {
    let mut w = workspace(fixture(false, "Second answer", "Output"));
    keys(&mut w, "2]a");
    assert_eq!(w.view.cursor, header(&w, 4));
    keys(&mut w, "[a");
    assert_eq!(w.view.cursor, header(&w, 2));
    keys(&mut w, "[t");
    assert_eq!(w.view.cursor, header(&w, 12));
    keys(&mut w, "]p");
    assert_eq!(w.view.cursor, header(&w, 3));
    keys(&mut w, "[e");
    assert_eq!(w.view.cursor, header(&w, 12));
    keys(&mut w, "]e");
    assert!(w.message.contains("No next visible Pi error"));
    input(&mut w, Input::Control('o'));
    assert_eq!(w.view.cursor, header(&w, 3));

    w.update_pi_buffer(
        w.active_document_id(),
        fixture(true, "Streaming", "Output"),
        false,
    );
    assert_eq!(w.view.cursor, header(&w, 3));
    keys(&mut w, "G");
    assert!(!w.view.pi_reading);
    w.update_pi_buffer(
        w.active_document_id(),
        fixture(true, "Another streamed word", "Output"),
        false,
    );
    assert_eq!(w.view.cursor, w.document.len() - 1);
    keys(&mut w, "2G");
    assert_eq!(w.cursor_line(), 1);
    assert!(w.view.pi_reading);
}

#[test]
fn streamed_render_waits_for_a_pending_motion_or_visual_selection() {
    let mut w = workspace(fixture(false, "Second answer", "Output"));
    let original = w.document.snapshot();
    input(&mut w, Input::Char(']'));
    w.pi.cached = Some(Box::new(fixture(true, "Streaming", "Output")));
    w.flush_pi_view();
    assert_eq!(w.document.snapshot(), original);
    input(&mut w, Input::Char('a'));
    assert_eq!(w.view.cursor, header(&w, 2));
    w.flush_pi_view();
    assert_ne!(w.document.snapshot(), original);
    assert_eq!(w.view.cursor, header(&w, 2));

    keys(&mut w, "Vj");
    let reading = w.document.snapshot();
    w.pi.cached = Some(Box::new(fixture(true, "Streamed again", "Output")));
    w.flush_pi_view();
    assert_eq!(w.document.snapshot(), reading);
    assert!(w.view.selection.is_some());
    input(&mut w, Input::Escape);
    w.flush_pi_view();
    assert_ne!(w.document.snapshot(), reading);
}

#[test]
fn conversation_search_defaults_to_prompts_can_include_replies_and_previews_exchange() {
    let mut w = workspace(fixture(false, "Second answer", "Output"));
    keys(&mut w, " pf");
    assert_eq!(w.picker().unwrap().title(), "Pi conversation");
    assert_eq!(w.picker().unwrap().len(), 2);
    input(&mut w, Input::Paste("syntax boundary".into()));
    assert!(w.picker().unwrap().is_empty());
    input(&mut w, Input::Control('f'));
    assert_eq!(w.picker().unwrap().query(), "syntax boundary");
    assert_eq!(w.picker().unwrap().len(), 1);

    let preview = w.next_picker_preview().unwrap().run();
    w.finish_picker_preview(preview);
    let Some(PickerPreview::Text { text, .. }) = w.picker().unwrap().prepared_preview() else {
        panic!("expected exchange preview");
    };
    let preview = text.to_string();
    assert!(preview.contains("Check the first exchange"));
    assert!(preview.contains("Found the syntax boundary"));
    assert!(!preview.contains("Tool:"));
    input(&mut w, Input::Enter);
    assert!(w.picker().is_none());
    assert_eq!(w.view.cursor, header(&w, 2));
    assert!(w.view.pi_reading);

    keys(&mut w, ":pifind");
    input(&mut w, Input::Enter);
    assert_eq!(w.picker().unwrap().len(), 2);
}

#[test]
fn tool_inspection_opens_a_literal_read_only_snapshot_and_returns_by_jump() {
    let mut w = workspace(fixture(
        false,
        "Second answer",
        "full output\nmarker beyond inline range",
    ));
    keys(&mut w, "]t");
    let caret = w.view.cursor;
    let transcript = w.active_document_id();
    keys(&mut w, "K");
    assert_ne!(w.active_document_id(), transcript);
    assert!(w.document.read_only_reason().is_some());
    let text = w.document.snapshot().to_string();
    assert!(text.contains("marker beyond inline range"));
    for notice in [
        "Partial output",
        "Pi clipped",
        "Den's size limit",
        "Non-text",
    ] {
        assert!(text.contains(notice), "missing notice: {notice}");
    }
    keys(&mut w, "dd");
    assert_eq!(w.document.snapshot().to_string(), text);
    // A render while inspecting the output must not invalidate the recorded jump.
    let next = render_pi_transcript(
        [
            message(
                1,
                PiEntryKind::User,
                "Check a longer prompt before the same tool",
            ),
            tool(false, "advanced output"),
            message(2, PiEntryKind::Assistant, "New reply"),
        ],
        0,
    )
    .unwrap();
    w.update_pi_buffer(transcript, next, false);
    input(&mut w, Input::Control('o'));
    assert_eq!(w.active_document_id(), transcript);
    assert_ne!(w.view.cursor, caret);
    assert_eq!(w.view.cursor, header(&w, 12));
}

#[test]
fn tool_inspection_opens_a_diff_without_result_text() {
    let mut call = tool(false, "");
    let detail = call.detail.as_mut().unwrap();
    detail.result = None;
    detail.diff = Some(PiToolDiff {
        text: "-1 old value\n+1 \t**transformed** text that wraps in a narrow pane\x1b\n".into(),
        partial: true,
        clipped: true,
    });
    let doc = render_pi_transcript([call], 0).unwrap();
    let mut w = workspace(doc);
    keys(&mut w, "K");
    assert_eq!(w.document.generated_label(), Some("Pi tool result"));
    let text = w.document.snapshot().to_string();
    assert!(!text.contains("Received text"));
    let diff_heading = text.find("Pi-reported diff").unwrap();
    let warning = text.find("Diff clipped by Den's size limit.").unwrap();
    let body = text.find("-1 old value").unwrap();
    assert!(diff_heading < warning && warning < body);
    assert!(text.contains("Partial diff from Pi."));
    assert!(text.contains("Not checked against disk."));
    assert!(text.contains("\t**transformed** text that wraps in a narrow pane�\n"));
    assert_eq!(w.document.pi_tone_at(diff_heading), PiTone::Tool);
    assert_eq!(w.document.pi_tone_at(warning), PiTone::Notice);

    let mut terminal = Terminal::new(TestBackend::new(32, 18)).unwrap();
    let theme = Theme::MACCHIATO;
    terminal
        .draw(|frame| render_with_theme(frame, &mut w, &theme))
        .unwrap();
    let buffer = terminal.backend().buffer();
    for (marker, color) in [("-", theme.git.deleted), ("+", theme.git.added)] {
        assert!(
            (0..buffer.area.height).any(|y| (0..buffer.area.width - 1).any(|x| {
                let cell = &buffer[(x, y)];
                cell.symbol() == marker
                    && cell.fg == Color::from(color)
                    && buffer[(x + 1, y)].symbol() == "1"
                    && buffer[(x + 1, y)].fg == Color::from(theme.foreground)
            })),
            "missing styled {marker}1 diff line"
        );
    }

    keys(&mut w, "/transformed");
    input(&mut w, Input::Enter);
    assert_eq!(w.view.cursor, text.find("transformed").unwrap());
    keys(&mut w, "yy");
    assert!(
        w.registers
            .get(None)
            .unwrap()
            .text()
            .starts_with("+1 \t**transformed**")
    );
}

#[test]
fn tool_snapshot_separates_payloads_and_only_repeats_a_diff_by_reference() {
    let body = "-1 old\n+1 new";
    let mut call = tool(false, "Applied edits.");
    let detail = call.detail.as_mut().unwrap();
    detail.diff = Some(PiToolDiff {
        text: body.into(),
        partial: false,
        clipped: true,
    });
    let report = Document::from_generated_text("Pi tool result", tool_snapshot(detail));
    let text = report.snapshot().to_string();
    let notice = text.find("Result clipped by Den's size limit.").unwrap();
    let received = text.find("Received text").unwrap();
    let output = text.find("Applied edits.").unwrap();
    let diff = text.find("Pi-reported diff").unwrap();
    assert!(notice < received && received < output && output < diff);
    assert_eq!(report.pi_tone_at(output), PiTone::Plain);
    assert!(text.find(body).unwrap() > diff);

    detail.result.as_mut().unwrap().text = body.into();
    let report = Document::from_generated_text("Pi tool result", tool_snapshot(detail));
    let text = report.snapshot().to_string();
    assert_eq!(text.matches(body).count(), 1);
    assert!(text.contains("Same text as the diff excerpt below."));
    assert!(text.contains("Result clipped by Den's size limit."));
    assert!(text.contains("Diff clipped by Den's size limit."));
}

#[test]
fn folding_thinking_and_compaction_returns_hidden_body_to_its_own_header() {
    for (key, block) in [(7, PiBlock::Thinking(7)), (8, PiBlock::Compaction(8))] {
        let render = |generation, expanded| {
            let mut section = PiSection {
                block: Some(block),
                ..PiSection::default()
            };
            section.line(
                if expanded {
                    "▾ Fold label"
                } else {
                    "▸ Fold label"
                },
                PiTone::Thinking,
            );
            if expanded {
                section.line("Long hidden body", PiTone::Thinking);
            }
            render_pi_transcript(
                [
                    tool(true, "Other fold"),
                    section,
                    message(10, PiEntryKind::Assistant, "Reply outside the fold"),
                ],
                generation,
            )
            .unwrap()
        };
        let mut w = workspace(render(0, true));
        w.view.cursor = w
            .document
            .snapshot()
            .to_string()
            .find("hidden body")
            .unwrap();
        assert!(
            matches!(w.handle(Input::Enter), Some(Effect::Pi(PiRequest::Tools(Some(found)))) if found == key)
        );
        w.update_pi_buffer(w.active_document_id(), render(1, false), false);
        assert!(w.document.line(w.cursor_line()).starts_with("▸ Fold label"));
    }
}

#[test]
fn tool_actions_ignore_live_separators_but_reach_literal_blank_lines() {
    for expanded in [false, true] {
        let output = "First line\n\nLast line\n";
        let mut call = tool(false, output);
        if expanded {
            call.fragments
                .push(PiFragment::Literal(output.into(), None, PiTone::Plain));
        }
        let doc =
            render_pi_transcript([call, message(2, PiEntryKind::Assistant, "Reply")], 0).unwrap();
        let mut w = workspace(doc);
        let transcript = w.active_document_id();
        assert_eq!(w.pi_fold_key_at_caret(), Some(12));
        if expanded {
            let internal_blank = w.document.line_start(2);
            w.land_at(internal_blank);
            assert_eq!(w.document.line(w.cursor_line()), "");
            keys(&mut w, "K");
            assert_eq!(w.document.generated_label(), Some("Pi tool result"));
            input(&mut w, Input::Control('o'));
            assert_eq!(w.active_document_id(), transcript);
            assert_eq!(w.view.cursor, internal_blank);
            assert!(matches!(
                w.handle(Input::Enter),
                Some(Effect::Pi(PiRequest::Tools(Some(12))))
            ));
        }
        let separator = w.document.line_of(header(&w, 2)) - 1;
        w.land_at(w.document.line_start(separator));
        assert_eq!(w.document.line(w.cursor_line()), "");
        assert_eq!(w.pi_fold_key_at_caret(), None);
        keys(&mut w, "K");
        assert_eq!(w.active_document_id(), transcript);
        assert_eq!(w.message, "No link under the caret");
        input(&mut w, Input::Enter);
        assert!(w.document.is_pi_draft());
    }
}

#[test]
fn enter_inside_fold_and_global_thinking_use_independent_actions() {
    let mut w = workspace(fixture(true, "Second answer", "Output"));
    w.view.cursor = w
        .document
        .snapshot()
        .to_string()
        .find("Inline detail")
        .unwrap();
    assert!(matches!(
        w.handle(Input::Enter),
        Some(Effect::Pi(PiRequest::Tools(Some(12))))
    ));
    assert!(w.view.pi_reading);
    assert!(w.handle(Input::Char(' ')).is_none());
    assert!(w.handle(Input::Char('p')).is_none());
    assert!(matches!(
        w.handle(Input::Char('T')),
        Some(Effect::Pi(PiRequest::ToggleThinking))
    ));
}
