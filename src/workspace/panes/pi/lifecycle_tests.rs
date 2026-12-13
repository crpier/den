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
            '\x19' => Input::Control('y'),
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
    saved(&mut w, generation, path);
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
            ("G", "  S", "Pi session info"),
            ("ggl", "K", "Pi tool result"),
            ("G", "  S", "Pi session info"),
        ] {
            keys(&mut w, movement);
            let caret = w.view.cursor;
            let top = (w.view.top_line, w.view.wrap_top);
            keys(&mut w, open);
            assert_eq!(w.document.generated_label(), Some(label));
            assert_eq!(w.active_pane(), reader);

            keys(&mut w, "  p");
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

fn saved(w: &mut Workspace, generation: u64, path: &Path) {
    update(w, generation, PiEvent::SessionFile(path.to_owned()));
    update(
        w,
        generation,
        PiEvent::SessionSaved(pi::PiSavedSession {
            path: path.to_owned(),
            id: path.file_stem().unwrap().to_string_lossy().into_owned(),
        }),
    );
}

fn switched(w: &mut Workspace, generation: u64, target: PiResume) -> u64 {
    let path = PathBuf::from(&target.session);
    let Some(PiRequest::Open { generation, .. }) =
        update(w, generation, PiEvent::SwitchClosed(target))
    else {
        panic!("expected new attachment: {}", w.message);
    };
    saved(w, generation, &path);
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
    keys(&mut w, "iA unsent draft\x1b  S");
    let reader = w.active_pane();
    let info = w.active_document_id();
    keys(&mut w, "  p\x03ggK");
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
    keys(&mut w, "  p");
    let target = switch(&mut w, &a);
    switched(&mut w, generation, target);
    assert_eq!(text(&w), "A unsent draft");
    assert_eq!(w.pane_count(), 2);
}

fn open_history(w: &mut Workspace, generation: u64) {
    let Some(Effect::PiHistory(read)) = keys(w, "  B") else {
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
                    keys(&mut w, "  n"),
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
            update(&mut w, generation, PiEvent::FreshSession);
        }
        assert_eq!(
            (w.active_pane(), w.active_document_id()),
            (source_pane, source)
        );
        assert_eq!(text(&w), "!source");
        assert_eq!(w.prompt().unwrap().text, "health");
        assert_eq!(w.pane_document_id(reader), Some(live));
        assert!(w.document_by_id(draft).unwrap().is_empty());
        assert_eq!(
            w.pi.drafts.rows().next().unwrap().value.text(),
            "A unsent draft"
        );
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
        keys(&mut w, "  n"),
        Some(Effect::Pi(PiRequest::Control(pi::PiControl::New)))
    ));
    update(&mut w, generation, PiEvent::FreshSession);
    assert_eq!(w.active_pane(), reader);
    assert_eq!(Some(w.active_document_id()), w.pi.transcript);
    assert!(!text(&w).contains("Last reply from A"));
    assert_views_retired(&mut w, &[result]);
    keys(&mut w, "  p\x03  p");
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.active_pane(), draft);
    assert!(w.document.is_empty());
}

fn fresh(w: &mut Workspace, generation: u64) {
    assert!(matches!(
        keys(w, ":pinew\n"),
        Some(Effect::Pi(PiRequest::Control(pi::PiControl::New)))
    ));
    update(w, generation, PiEvent::FreshSession);
    assert!(update(w, generation, PiEvent::Ready).is_none());
}

fn open_new(w: &mut Workspace, directory: &Path) -> u64 {
    let Some(Effect::Pi(PiRequest::Open {
        generation,
        directory: cwd,
        session: None,
    })) = keys(w, ":pi\n")
    else {
        panic!("expected :pi to start in the project: {}", w.message);
    };
    assert_eq!(cwd, directory);
    assert!(update(w, generation, PiEvent::Ready).is_none());
    generation
}

#[test]
fn prospective_drafts_from_both_start_paths_survive_close_and_disconnect() {
    let root = tempfile::tempdir().unwrap();
    for in_process in [false, true] {
        for close in [false, true] {
            let (mut w, generation) = if in_process {
                started(&root.path().join("saved.jsonl"), 100, 30)
            } else {
                let mut w = Workspace::new(Document::from_text("source"));
                w.layout_panes(100, 30);
                w.set_project_root(Some(root.path().to_owned()));
                let generation = open_new(&mut w, root.path());
                (w, generation)
            };
            w.set_project_root(Some(root.path().to_owned()));
            if in_process {
                fresh(&mut w, generation);
            }
            update(
                &mut w,
                generation,
                PiEvent::SessionFile(root.path().join("prospective.jsonl")),
            );
            keys(&mut w, "iPRIVATE\x1b");
            if close {
                assert!(matches!(
                    keys(&mut w, ":piclose\nk"),
                    Some(Effect::Pi(PiRequest::Close))
                ));
            }
            keys(&mut w, "A late-edit\x1b");
            update(
                &mut w,
                generation,
                PiEvent::Ended((!close).then(|| "lost Pi".into())),
            );
            let generation = open_new(&mut w, root.path());
            assert_eq!(text(&w), "PRIVATE late-edit");
            assert_eq!(w.pi_queue_count(), 0);
            keys(&mut w, "u");
            assert_eq!(text(&w), "PRIVATE late-edit");
            assert!(matches!(
                keys(&mut w, ":piclose\nd"),
                Some(Effect::Pi(PiRequest::Close))
            ));
            update(&mut w, generation, PiEvent::Ended(None));
            keys(&mut w, ":qa\n");
            assert!(w.should_quit);
        }
    }
}

#[test]
fn switching_away_from_a_prospective_session_keeps_two_distinct_drafts_reachable() {
    let root = tempfile::tempdir().unwrap();
    let saved_file = root.path().join("saved.jsonl");
    let (mut w, generation) = started(&saved_file, 100, 30);
    fresh(&mut w, generation);
    update(
        &mut w,
        generation,
        PiEvent::SessionFile(root.path().join("future-1.jsonl")),
    );
    keys(&mut w, "iFIRST unsent\x1b");
    fresh(&mut w, generation);
    assert!(w.document.is_empty());
    update(
        &mut w,
        generation,
        PiEvent::SessionFile(root.path().join("future-2.jsonl")),
    );
    keys(&mut w, "iSECOND unsent\x1b");
    let target = switch(&mut w, &saved_file);
    let generation = switched(&mut w, generation, target);
    assert!(w.document.is_empty());
    assert_eq!(w.pi_queue_count(), 2);
    keys(&mut w, ":piqueue\n");
    let panel = w.pi_queue_panel().unwrap();
    assert_eq!(panel.action_hint(), "dd recover");
    assert!(
        panel
            .selected_origin()
            .unwrap()
            .starts_with("future-1.jsonl")
    );
    keys(&mut w, "dd");
    assert_eq!(w.registers.get(None).unwrap().text(), "FIRST unsent\n");
    keys(&mut w, "dd");
    assert_eq!(w.registers.get(None).unwrap().text(), "SECOND unsent\n");
    assert_eq!(w.pi_queue_count(), 0);
    assert!(w.document.is_empty());
    keys(&mut w, "\x03:qa\n");
    assert!(matches!(w.take_pi_quit_request(), Some(PiRequest::Quit)));
    update(&mut w, generation, PiEvent::Ended(None));
    assert!(w.should_quit);
}

#[test]
fn fresh_session_inherits_pi_cwd_but_does_not_seed_a_different_project() {
    let pi_cwd = tempfile::tempdir().unwrap();
    let den_project = tempfile::tempdir().unwrap();
    let (mut w, generation) = started(&pi_cwd.path().join("saved.jsonl"), 100, 30);
    w.set_project_root(Some(den_project.path().to_owned()));
    fresh(&mut w, generation);
    assert_eq!(w.attached_pi_directory(), Some(pi_cwd.path()));
    keys(&mut w, "iB only\x1b");
    assert!(matches!(
        keys(&mut w, ":piclose\nk"),
        Some(Effect::Pi(PiRequest::Close))
    ));
    update(&mut w, generation, PiEvent::Ended(None));
    open_new(&mut w, den_project.path());
    assert!(w.document.is_empty());
    assert_eq!(w.pi_queue_rows().next().unwrap().value.text(), "B only");
    assert_eq!(w.pi_queue_count(), 1);
}

#[test]
fn draft_after_first_prompt_restores_only_to_the_verified_saved_conversation() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("persisted.jsonl");
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(100, 30);
    w.set_project_root(Some(root.path().to_owned()));
    let generation = open_new(&mut w, root.path());
    update(&mut w, generation, PiEvent::SessionFile(file.clone()));
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = keys(&mut w, "ifirst prompt\x19") else {
        panic!("expected a prompt");
    };
    update(
        &mut w,
        generation,
        PiEvent::Delivered {
            id: submission.id,
            result: Ok(()),
        },
    );
    saved(&mut w, generation, &file);
    update(&mut w, generation, PiEvent::Ready);
    keys(&mut w, "  pifor the same conversation\x1b");
    let _ = switch(&mut w, &root.path().join("other.jsonl"));
    update(
        &mut w,
        generation,
        PiEvent::SwitchRefused {
            reason: "refused".into(),
            busy: false,
        },
    );
    assert_eq!(text(&w), "for the same conversation");
    assert_eq!(w.pi_queue_count(), 0);
    assert!(matches!(
        keys(&mut w, ":piclose\nk"),
        Some(Effect::Pi(PiRequest::Close))
    ));
    update(&mut w, generation, PiEvent::Ended(None));
    let generation = open_new(&mut w, root.path());
    assert!(w.document.is_empty());
    let target = switch(&mut w, &file);
    let Some(PiRequest::Open { generation, .. }) =
        update(&mut w, generation, PiEvent::SwitchClosed(target))
    else {
        panic!("expected a new attachment");
    };
    update(&mut w, generation, PiEvent::SessionFile(file.clone()));
    update(
        &mut w,
        generation,
        PiEvent::SessionSaved(pi::PiSavedSession {
            path: file.clone(),
            id: "different-native-id".into(),
        }),
    );
    update(&mut w, generation, PiEvent::Ready);
    assert!(w.document.is_empty());
    assert_eq!(w.pi_queue_count(), 1);
    let target = switch(&mut w, &file);
    switched(&mut w, generation, target);
    assert_eq!(text(&w), "for the same conversation");
    assert_eq!(w.pi_queue_count(), 0);
}

#[test]
fn edited_or_ambiguous_saved_drafts_are_never_overwritten_or_arbitrarily_loaded() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.jsonl");
    let b = root.path().join("b.jsonl");
    let (mut w, generation) = started(&a, 100, 30);
    keys(&mut w, "ifirst A\x1b");
    let target = switch(&mut w, &b);
    let generation = switched(&mut w, generation, target);
    let target = switch(&mut w, &a);
    let Some(PiRequest::Open { generation, .. }) =
        update(&mut w, generation, PiEvent::SwitchClosed(target))
    else {
        panic!("expected a new attachment");
    };
    keys(&mut w, "isecond A\x1b");
    saved(&mut w, generation, &a);
    update(&mut w, generation, PiEvent::Ready);
    assert_eq!(text(&w), "second A");
    let target = switch(&mut w, &a);
    switched(&mut w, generation, target);
    assert!(w.document.is_empty());
    assert!(
        w.pi_queue_rows()
            .map(|row| row.value.text())
            .eq(["first A", "second A"])
    );
}

#[test]
fn restored_drafts_and_queue_projection_load_rich_content_without_synthetic_undo() {
    use crate::document::{ImageReference, RichPart, RichSpan, RichText};

    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.jsonl");
    let b = root.path().join("b.jsonl");
    let quote_text = "prose\nquote\n";
    let quote = RichText::new(
        quote_text,
        vec![RichSpan {
            range: 6..quote_text.len(),
            part: RichPart::Annotation {
                label: "src:1".into(),
            },
        }],
    )
    .unwrap();
    let image = RichText::image(ImageReference {
        label: "[image]".into(),
        bytes: [1, 2, 3].into(),
        mime_type: "image/png".into(),
        filename: Some("fixture.png".into()),
        pixel_size: None,
    })
    .unwrap();
    let mut mixed = String::new();
    let mut spans = Vec::new();
    quote.append_to(&mut mixed, &mut spans);
    image.append_to(&mut mixed, &mut spans);
    for content in [
        RichText::plain("prose"),
        quote,
        image,
        RichText::new(mixed, spans).unwrap(),
    ] {
        let (mut w, generation) = started(&a, 100, 30);
        w.document
            .replace_rich(0..0, content.clone(), 0, 0)
            .unwrap();
        let target = switch(&mut w, &b);
        let generation = switched(&mut w, generation, target);
        keys(&mut w, ":piqueue\n");
        let projection = &w.pi_queue_panel().unwrap().buffer.document;
        assert_eq!(projection.rich_content(), content);
        assert_eq!(projection.revision(), 0);
        keys(&mut w, "\x03");
        let target = switch(&mut w, &a);
        let generation = switched(&mut w, generation, target);
        assert!(!w.document.is_dirty());
        assert_eq!(w.document.rich_content(), content);
        assert_eq!(
            w.document.annotation_on_line(1).is_some(),
            content.text().starts_with(quote_text)
        );
        keys(&mut w, "uiX\x1b");
        assert_ne!(w.document.rich_content(), content);
        keys(&mut w, "uu");
        assert_eq!(w.document.rich_content(), content);
        let target = switch(&mut w, &b);
        switched(&mut w, generation, target);
        keys(&mut w, ":piqueue\ndd");
        assert_eq!(
            w.registers.get(None),
            Some(&RegisterValue::from_content(
                content,
                crate::editing::registers::RegisterKind::Linewise,
            ))
        );
        assert!(w.document.is_empty());
    }
}

#[test]
fn unsent_recoveries_use_their_own_budget_and_survive_delivery_failure() {
    let root = tempfile::tempdir().unwrap();
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(100, 30);
    w.set_project_root(Some(root.path().to_owned()));
    let generation = open_new(&mut w, root.path());
    for n in 1..=17 {
        keys(&mut w, &format!("idraft {n}\x1b"));
        fresh(&mut w, generation);
        assert_eq!(w.pi_queue_count(), n);
        assert_eq!(w.pi.delivery.len(), 0);
    }
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = keys(&mut w, "isubmission\x19") else {
        panic!("expected a prompt");
    };
    assert_eq!(submission.message.text(), "submission");
    keys(&mut w, "  pA changed\x1b");
    update(
        &mut w,
        generation,
        PiEvent::Delivered {
            id: submission.id,
            result: Err("refused".into()),
        },
    );
    assert!(update(&mut w, generation, PiEvent::Ready).is_none());
    assert_eq!(text(&w), "submission changed");
    assert_eq!(w.pi.delivery.len(), 1);
    assert_eq!(w.pi_queue_count(), 18);
    keys(&mut w, ":piqueue\ndd");
    assert_eq!(w.registers.get(None).unwrap().text(), "submission\n");
    assert_eq!(w.pi.delivery.len(), 0);
    keys(&mut w, "dd\x03");
    assert_eq!(w.registers.get(None).unwrap().text(), "draft 1\n");
    assert_eq!(w.pi_queue_count(), 16);
    assert_eq!(text(&w), "submission changed");

    // Delivery still has its own hard limit and no implicit resend on recovery.
    update(&mut w, generation, PiEvent::Busy);
    keys(&mut w, "dd");
    for n in 1..=17 {
        assert!(keys(&mut w, &format!("ifollow-up {n}\x19")).is_none());
        assert_eq!(w.pi.delivery.len(), n.min(16));
    }
    assert_eq!(text(&w), "follow-up 17");
    assert!(w.message.contains("delivery storage is full"));
}

#[test]
fn the_inactive_bound_does_not_evict_or_lose_the_editable_disconnected_draft() {
    let root = tempfile::tempdir().unwrap();
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(100, 30);
    w.set_project_root(Some(root.path().to_owned()));
    let generation = open_new(&mut w, root.path());
    for n in 1..=64 {
        keys(&mut w, &format!("idraft {n}\x1b"));
        fresh(&mut w, generation);
    }
    keys(&mut w, "iactive\x1b");
    for command in [":pinew\n", ":pi other\n"] {
        assert!(keys(&mut w, command).is_none());
        assert!(w.message.contains("draft storage full"));
    }
    update(
        &mut w,
        generation,
        PiEvent::Ended(Some("disconnected".into())),
    );
    assert!(keys(&mut w, ":pi other\n").is_none());
    assert_eq!(text(&w), "active");
    let generation = open_new(&mut w, root.path());
    assert_eq!(text(&w), "active");
    assert_eq!(w.pi_queue_count(), 64);
    keys(&mut w, ":piqueue\ndd\x03");
    assert_eq!(w.registers.get(None).unwrap().text(), "draft 1\n");
    fresh(&mut w, generation);
    assert!(w.document.is_empty());
    assert_eq!(w.pi_queue_count(), 64);
    assert_eq!(w.pi_queue_rows().last().unwrap().value.text(), "active");
}

fn complete_buffer_picker(w: &mut Workspace, mut effect: Option<Effect>) {
    while let Some(Effect::Picker(request)) = effect {
        effect = w.finish_picker(request.run());
    }
    assert!(effect.is_none());
}

fn filter_buffer_picker(w: &mut Workspace, pattern: &str) {
    let effect = w.handle(Input::Paste(pattern.into()));
    complete_buffer_picker(w, effect);
    assert_eq!(w.picker().unwrap().len(), 1, "{pattern}");
}

fn pick_buffer(w: &mut Workspace, command: &str, pattern: &str) {
    let effect = keys(w, command);
    complete_buffer_picker(w, effect);
    let effect = w.handle(Input::Control('t')); // Fuzzy → Regex
    complete_buffer_picker(w, effect);
    filter_buffer_picker(w, pattern);
}

#[test]
fn buffer_opens_restore_the_two_pi_windows_without_duplicating_them() {
    let root = tempfile::tempdir().unwrap();
    let (mut w, generation) = started(&root.path().join("session.jsonl"), 108, 30);
    let pi_tab = w.active_tab_id();
    let draft = w.active_document_id();
    let draft_pane = w.active_pane();
    keys(&mut w, "iunsent draft\x1b0lll");
    let draft_caret = w.view.cursor;
    for split in [":split\n", ":vs\n"] {
        keys(&mut w, split);
        assert_eq!(w.active_pane(), draft_pane);
        assert_eq!(w.pane_count(), 2);
        assert!(w.message.contains("one window in the Pi tab"));
    }
    keys(&mut w, "\x03ggl");
    let live = w.active_document_id();
    let live_pane = w.active_pane();
    let live_caret = w.view.cursor;
    keys(&mut w, ":vsplit\ngT");
    assert_eq!(w.pane_count(), 1);
    pick_buffer(&mut w, ":buffers\n", "^Pi$");
    assert!(w.handle(Input::Control('o')).is_none());
    assert!(w.picker().is_none());
    assert_eq!(w.active_pane(), live_pane);
    assert_eq!(w.view.cursor, live_caret);
    assert_eq!(w.pane_count(), 2);
    keys(&mut w, ":clo\ngT"); // Keep the live buffer hidden in the Pi tab.
    let source_pane = w.active_pane();
    let source_tab = w.active_tab_id();
    let source = w.active_document_id();
    pick_buffer(&mut w, ":buffers\n", "^Pi$");
    assert!(w.handle(Input::Control('o')).is_none());
    assert!(w.picker().is_some());
    assert_eq!(w.active_pane(), source_pane);
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.picker().is_none());
    assert_eq!(w.active_tab_id(), pi_tab);
    assert_eq!(w.active_document_id(), live);
    assert_eq!(w.view.cursor, live_caret);
    let reader = w.active_pane();
    let areas = w.layout_panes(108, 30);
    let y = |pane| areas.iter().find(|(id, _)| *id == pane).unwrap().1.y;
    assert!(y(reader) < y(draft_pane));

    keys(&mut w, "  p:close\ngT"); // Now hide the draft instead.
    for split in [Input::Control('s'), Input::Control('v')] {
        pick_buffer(&mut w, "s ", "^Pi prompt$");
        assert!(w.handle(split).is_none());
        assert_eq!(w.active_pane(), source_pane);
        assert!(w.message.contains("one window in the Pi tab"));
        assert!(w.picker().is_some());
        keys(&mut w, "\x03");
    }
    pick_buffer(&mut w, ":buffers\n", "^Pi prompt$");
    assert!(w.handle(Input::Tab).is_none());
    let effect = w.handle(Input::Control('u'));
    complete_buffer_picker(&mut w, effect);
    filter_buffer_picker(&mut w, "No Name");
    assert!(w.handle(Input::Tab).is_none());
    for accept in [Input::Enter, Input::Control('v')] {
        assert!(w.handle(accept).is_none());
        assert!(w.picker().is_some());
        assert_eq!(w.active_pane(), source_pane);
        assert!(w.message.contains("one window in the Pi tab"));
    }
    keys(&mut w, "\x03:bnext\n:bp\n");
    assert_eq!(w.active_document_id(), source);
    pick_buffer(&mut w, ":buffers\n", "^Pi prompt$");
    assert!(w.handle(Input::Enter).is_none());
    let draft_pane = w.active_pane();
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.view.cursor, draft_caret);
    assert_eq!(text(&w), "unsent draft");
    keys(&mut w, "  /");
    assert!(w.picker().is_some(), "{}", w.message);
    keys(&mut w, "\x03:new\n"); // Its alternate is Pi, but it is not the draft window.
    let scratch = w.active_document_id();
    keys(&mut w, ":bn\n:bprevious\n");
    assert_eq!(w.active_document_id(), scratch);
    assert!(w.handle(Input::Control('6')).is_none());
    assert_eq!(w.active_pane(), draft_pane);
    assert_eq!(w.pane_document_id(reader), Some(live));
    for id in [draft, live] {
        assert_eq!(w.buffer_memberships()[&id], [(2, true)]);
        assert_eq!(
            w.panes
                .ids()
                .iter()
                .filter(|&&pane| w.pane_document_id(pane) == Some(id))
                .count(),
            1
        );
    }

    keys(&mut w, ":tabclose\n");
    assert_eq!(w.active_tab_id(), source_tab);
    assert_eq!(w.tab_count(), 1);
    assert_eq!(w.attached_pi_generation(), Some(generation));
    update(&mut w, generation, PiEvent::View(Box::new(transcript())));
    assert_eq!(w.tab_count(), 1);
    assert!(keys(&mut w, "  p").is_none());
    assert_ne!(w.active_tab_id(), pi_tab);
    assert_eq!(w.tab_count(), 2);
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.view.cursor, draft_caret);
    assert_eq!(text(&w), "unsent draft");
    keys(&mut w, "\x03gT");
    assert_eq!(w.active_pane(), source_pane);
    assert_eq!(w.active_document_id(), source);
}

#[test]
fn pi_queue_uses_the_current_reader_and_reports_why_it_cannot_fit() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.jsonl");
    std::fs::write(&path, concat!(
        "{\"type\":\"session\",\"version\":3,\"id\":\"session-a\"}\n",
        "{\"type\":\"message\",\"id\":\"leaf\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"A ONLY\"}}\n",
    )).unwrap();
    let (mut w, generation) = started(&path, 108, 30);
    update(&mut w, generation, PiEvent::Busy);
    assert!(keys(&mut w, "iqueued message\x19").is_none());
    assert_eq!(w.pi_queue_count(), 1);
    keys(&mut w, "\x03");
    let reader = w.active_pane();
    for view in ["live", "info", "tool", "saved"] {
        keys(&mut w, ":pihistory live\ngg");
        match view {
            "info" => {
                keys(&mut w, "  S");
            }
            "tool" => {
                keys(&mut w, "K");
            }
            "saved" => open_history(&mut w, generation),
            _ => {}
        }
        w.layout_panes(108, 30);
        // G returns from saved history, so use ordinary movement there.
        keys(&mut w, if view == "saved" { "jl" } else { "G0l" });
        let document = w.active_document_id();
        let position = (w.view.cursor, w.view.top_line, w.view.wrap_top);
        assert_eq!(w.active_pane(), reader);
        if view == "info" {
            keys(&mut w, "  p:close\n"); // Opening the draft again must not restore live over info.
        }
        keys(&mut w, "  u");
        assert!(w.pi_queue_focused(), "{view}: {}", w.message);
        let layout = w.layout_panes(108, 30);
        let area = layout.iter().find(|(pane, _)| *pane == reader).unwrap().1;
        assert!(w.pi_queue_panel_height(reader, area.height) >= 2);
        assert_eq!(w.pane_document_id(reader), Some(document));
        keys(&mut w, "\x1b");
        let (_, reader_view) = w.pane_content(reader).unwrap();
        assert_eq!(
            (reader_view.cursor, reader_view.top_line),
            (position.0, position.1),
            "{view}"
        );
        assert!(
            reader_view.wrap_top == position.2,
            "{view} wrap position changed"
        );
    }

    w.layout_panes(18, 2);
    keys(&mut w, ":piqueue\n");
    assert!(!w.pi_queue_focused());
    assert!(w.message.contains("Make room"), "{}", w.message);
    w.layout_panes(108, 30);
    keys(&mut w, "\x03:close\n  u");
    assert!(!w.pi_queue_focused());
    assert!(
        w.message.contains("Open a Pi reading pane"),
        "{}",
        w.message
    );
    assert_eq!(w.pane_count(), 1);
    keys(&mut w, ":pihistory live\n  u");
    assert!(w.pi_queue_focused(), "{}", w.message);
    assert_eq!(w.pi_queue_count(), 1);
}

#[test]
fn working_files_and_pi_snapshots_keep_their_ordinary_open_behavior() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("working.txt");
    std::fs::write(&file, "working source\n").unwrap();
    let (mut w, generation) = started(&root.path().join("a.jsonl"), 108, 30);
    keys(&mut w, "  S");
    let reader = w.active_pane();
    let info = w.active_document_id();
    keys(&mut w, ":vnew\n");
    let copy = w.active_pane();
    pick_buffer(&mut w, ":buffers\n", "^Pi session info$");
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.active_pane(), copy);
    assert_eq!(w.active_document_id(), info);
    let pi_tab = w.active_tab_id();
    keys(&mut w, "gT");
    let source_tab = w.active_tab_id();
    keys(&mut w, &format!("i{} \x1b0", file.display()));
    let Some(Effect::Open(open)) = keys(&mut w, "gf") else {
        panic!("{}", w.message)
    };
    w.finish_open(open.read(None));
    assert_eq!(w.document.path(), Some(file.as_path()));
    assert_eq!(w.active_tab_id(), source_tab);
    keys(&mut w, "iunsaved: \x1b");
    let working = w.active_document_id();

    pick_buffer(&mut w, ":buffers\n", "^Pi session info$");
    assert!(w.handle(Input::Control('v')).is_none());
    assert_eq!(w.active_document_id(), info);
    assert_eq!(w.active_tab_id(), source_tab);
    assert_eq!(w.pane_count(), 2);
    assert!(w.document.read_only_reason().is_some());

    // Retirement refills only the owning reader, not copies of its snapshot.
    fresh(&mut w, generation);
    assert_eq!(w.active_tab_id(), source_tab);
    assert_eq!(w.active_document_id(), working);
    assert_eq!(text(&w), "unsaved: working source\n");
    assert_eq!(w.pane_document_id(reader), w.pi.transcript);
    assert_ne!(w.pane_document_id(copy), w.pi.transcript);
    assert!(w.document_by_id(info).is_none());
    assert!(w.focus_tab(pi_tab));
    assert_eq!(w.pane_document_id(reader), w.pi.transcript);
}
