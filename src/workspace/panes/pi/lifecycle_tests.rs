use super::*;
use crate::document::rendered_markdown::{
    PiEntryKind, PiSection, PiTone, PiToolDetail, PiToolResult, render_conversation,
    render_pi_transcript,
};

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x03' => Input::Control('c'),
            c => Input::Char(c),
        };
        if let Some(next) = w.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn update(w: &mut Workspace, generation: u64, event: PiEvent) -> Option<PiRequest> {
    w.finish_pi(PiUpdate { generation, event })
}

fn text(w: &Workspace) -> String {
    w.document.snapshot().to_string()
}

fn transcript() -> Document {
    let mut tool = PiSection {
        block: Some(PiBlock::Tool {
            key: 33,
            turn: 32,
            foldable: true,
        }),
        entries: vec![(33, PiEntryKind::Tool, None)],
        detail: Some(PiToolDetail {
            path: None,
            result: Some(PiToolResult {
                text: "A ONLY".into(),
                partial: false,
                error: false,
                den_clipped: false,
                pi_clipped: false,
                non_text: false,
            }),
            diff: None,
        }),
        ..PiSection::default()
    };
    tool.line("▸ Tool: read · done", PiTone::Success);
    let mut reply = PiSection {
        block: Some(PiBlock::Message(64)),
        entries: vec![(64, PiEntryKind::Assistant, None)],
        ..PiSection::default()
    };
    for _ in 0..30 {
        reply.line(
            "A reply with several words that wrap in a narrow pane",
            PiTone::Plain,
        );
    }
    reply.line("Last reply from A", PiTone::Plain);
    render_pi_transcript([tool, reply], 0).unwrap()
}

fn started(path: &Path, width: u16, height: u16) -> (Workspace, u64) {
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(width, height);
    let Some(PiRequest::Open { generation, .. }) = w.start_pi(
        path.parent().unwrap().to_owned(),
        Some(path.to_str().unwrap().to_owned()),
        true,
    ) else {
        panic!("expected Pi attachment: {}", w.message);
    };
    update(
        &mut w,
        generation,
        PiEvent::SessionWorkingDirectory(path.parent().unwrap().to_owned()),
    );
    update(&mut w, generation, PiEvent::SessionFile(path.to_owned()));
    update(&mut w, generation, PiEvent::View(Box::new(transcript())));
    update(&mut w, generation, PiEvent::Ready);
    (w, generation)
}

#[test]
fn pi_reader_returns_to_the_same_pane_and_caret_from_session_info_and_tool_output() {
    let root = tempfile::tempdir().unwrap();
    for (width, height) in [(65, 17), (112, 33)] {
        let (mut w, _) = started(&root.path().join("a.jsonl"), width, height);
        let draft = w.active_document_id();
        let draft_pane = w.active_pane();
        keys(&mut w, "iunsent draft\x1b");
        let draft_caret = w.view.cursor;
        keys(&mut w, "\x03G");
        let live = w.active_document_id();
        let reader = w.active_pane();
        let layout = w.panes.areas();
        for (movement, open, label) in [
            ("G", " pS", "Pi session info"),
            ("ggl", "K", "Pi tool result"),
            ("G", " pS", "Pi session info"),
        ] {
            keys(&mut w, movement);
            let caret = w.view.cursor;
            let top = (w.view.top_line, w.view.wrap_top);
            keys(&mut w, open);
            assert_eq!(w.document.generated_label(), Some(label));
            assert_eq!(w.active_pane(), reader);

            keys(&mut w, " pp");
            assert_eq!(
                (w.active_pane(), w.active_document_id()),
                (draft_pane, draft)
            );
            assert_eq!(text(&w), "unsent draft");
            assert_eq!(w.view.cursor, draft_caret);
            keys(&mut w, "\x03");
            assert_eq!((w.active_pane(), w.active_document_id()), (reader, live));
            assert_eq!(w.view.cursor, caret);
            assert!((w.view.top_line, w.view.wrap_top) == top);
            assert_eq!(w.panes.areas(), layout);
        }
        keys(&mut w, "\n\x1b");
        assert_eq!(
            (w.active_pane(), w.active_document_id()),
            (draft_pane, draft)
        );
        assert_eq!(text(&w), "unsent draft");
        assert_eq!(w.panes.areas(), layout);
    }
}

fn switch(w: &mut Workspace, path: &Path) -> PiResume {
    let Some(Effect::Pi(PiRequest::Switch(target))) = keys(w, &format!(":pi {}\n", path.display()))
    else {
        panic!("expected switch: {}", w.message);
    };
    target
}

fn switched(w: &mut Workspace, generation: u64, target: PiResume) -> u64 {
    let Some(PiRequest::Open { generation, .. }) =
        update(w, generation, PiEvent::SwitchClosed(target))
    else {
        panic!("expected new attachment: {}", w.message);
    };
    update(w, generation, PiEvent::Ready);
    generation
}

fn assert_views_retired(w: &mut Workspace, retired: &[DocumentId]) {
    for &id in retired {
        assert!(w.document_by_id(id).is_none());
    }
    for movement in ["]b", "[b"] {
        for _ in 0..4 {
            keys(w, movement);
            assert!(!retired.contains(&w.active_document_id()));
            assert!(!text(w).contains("A ONLY"));
        }
    }
}

#[test]
fn pi_switch_from_result_replaces_the_reading_pane_and_restores_the_target_draft() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.jsonl");
    let b = root.path().join("b.jsonl");
    let (mut w, generation) = started(&b, 65, 17);
    let draft = w.active_document_id();
    let live = w.pi.transcript.unwrap();
    keys(&mut w, "iB unsent draft\x1b");
    let target = switch(&mut w, &a);
    let generation = switched(&mut w, generation, target);
    update(&mut w, generation, PiEvent::View(Box::new(transcript())));
    keys(&mut w, "iA unsent draft\x1b pS");
    let reader = w.active_pane();
    let info = w.active_document_id();
    keys(&mut w, " pp\x03ggK");
    assert!(text(&w).contains("A ONLY"));
    let result = w.active_document_id();
    assert_ne!(result, info);

    let target = switch(&mut w, &b);
    let generation = switched(&mut w, generation, target);
    assert_eq!(w.pane_document_id(reader), Some(live));
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(text(&w), "B unsent draft");
    assert!(
        !w.document_by_id(live)
            .unwrap()
            .snapshot()
            .to_string()
            .contains("Last reply from A")
    );
    let b_view = render_conversation(["# Pi", "Latest reply from B"]).unwrap();
    update(&mut w, generation, PiEvent::View(Box::new(b_view)));
    keys(&mut w, "\x03G");
    assert_eq!(w.active_pane(), reader);
    assert!(text(&w).contains("Latest reply from B"));
    assert_views_retired(&mut w, &[info, result]);
    keys(&mut w, " pp");
    let target = switch(&mut w, &a);
    switched(&mut w, generation, target);
    assert_eq!(text(&w), "A unsent draft");
    assert_eq!(w.pane_count(), 2);
}

fn open_history(w: &mut Workspace, generation: u64) {
    let Some(Effect::PiHistory(read)) = keys(w, " pB") else {
        panic!("expected history request: {}", w.message);
    };
    let Some(PiRequest::HistoryLeaf { request, .. }) = w.finish_pi_history(read.run()) else {
        panic!("expected Pi leaf probe: {}", w.message);
    };
    update(
        w,
        generation,
        PiEvent::HistoryLeaf {
            request,
            result: Ok(Some("leaf".into())),
        },
    );
    let read = w.next_pi_history_page().unwrap();
    w.finish_pi_history(read.run());
    assert!(w.pi_history_focused());
    assert!(text(w).contains("A ONLY"));
}

#[test]
fn pi_parked_reading_pane_rebinds_without_moving_focus_on_switch_or_fresh_session() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.jsonl");
    std::fs::write(&a, concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"session-a\"}\n",
        "{\"type\":\"message\",\"id\":\"leaf\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"A ONLY\"}}\n",
    )).unwrap();
    enum Handoff {
        SwitchFromHistory,
        SwitchFromSource,
        FreshFromHistory,
    }
    let b = root.path().join("b.jsonl");
    for handoff in [
        Handoff::SwitchFromHistory,
        Handoff::SwitchFromSource,
        Handoff::FreshFromHistory,
    ] {
        let (mut w, generation) = started(&a, 65, 17);
        let draft = w.active_document_id();
        let live = w.pi.transcript.unwrap();
        keys(&mut w, "iA unsent draft\x1b");
        open_history(&mut w, generation);
        let obsolete = w.active_document_id();
        let reader = w.active_pane();
        let pi_tab = w.active_tab_id();
        let mut target = match handoff {
            Handoff::SwitchFromHistory => Some(switch(&mut w, &b)),
            Handoff::SwitchFromSource => None,
            Handoff::FreshFromHistory => {
                assert!(matches!(
                    keys(&mut w, " pn"),
                    Some(Effect::Pi(PiRequest::Control(pi::PiControl::New)))
                ));
                None
            }
        };
        keys(&mut w, "gTi!\x1b");
        let source = w.active_document_id();
        let source_pane = w.active_pane();
        if matches!(handoff, Handoff::SwitchFromSource) {
            target = Some(switch(&mut w, &b));
        }
        assert_eq!(w.active_document_id(), source, "switch request stole focus");
        keys(&mut w, ":health"); // The shutdown acknowledgment must leave this prompt alone.
        if let Some(target) = target {
            switched(&mut w, generation, target);
        } else {
            update(
                &mut w,
                generation,
                PiEvent::FreshSession {
                    previous_file: Some(a.clone()),
                },
            );
        }
        assert_eq!(
            (w.active_pane(), w.active_document_id()),
            (source_pane, source)
        );
        assert_eq!(text(&w), "!source");
        assert_eq!(w.prompt().unwrap().text, "health");
        assert_eq!(w.pane_document_id(reader), Some(live));
        assert!(w.document_by_id(draft).unwrap().is_empty());
        assert!(w.pi.held.contains_key(&DraftKey::File(a.clone())));
        keys(&mut w, "\x03");
        assert!(w.focus_tab(pi_tab));
        if matches!(handoff, Handoff::SwitchFromHistory) {
            keys(&mut w, "\x03");
        }
        assert_eq!(w.active_pane(), reader);
        assert_eq!(w.active_document_id(), live);
        assert!(!text(&w).contains("Last reply from A"));
        assert_views_retired(&mut w, &[obsolete]);
    }
}

#[test]
fn pi_fresh_from_tool_result_keeps_focus_on_the_empty_reader() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.jsonl");
    let (mut w, generation) = started(&a, 65, 17);
    let draft = w.active_pane();
    keys(&mut w, "iA unsent draft\x1b\x03ggK");
    assert!(text(&w).contains("A ONLY"));
    let result = w.active_document_id();
    let reader = w.active_pane();
    assert!(matches!(
        keys(&mut w, " pn"),
        Some(Effect::Pi(PiRequest::Control(pi::PiControl::New)))
    ));
    update(
        &mut w,
        generation,
        PiEvent::FreshSession {
            previous_file: Some(a),
        },
    );
    assert_eq!(w.active_pane(), reader);
    assert_eq!(Some(w.active_document_id()), w.pi.transcript);
    assert!(!text(&w).contains("Last reply from A"));
    assert_views_retired(&mut w, &[result]);
    keys(&mut w, " pp\x03 pp");
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.active_pane(), draft);
    assert!(w.document.is_empty());
}
