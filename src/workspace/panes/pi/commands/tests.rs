use super::*;
use crate::{
    document::Document,
    editing::{Input, panes::PaneCommand},
    workspace::{PiEvent, PiUpdate, completion::Kind},
};

fn fixture(label: &str, kind: PiCommandKind, detail: &str) -> PiDiscoveredCommand {
    PiDiscoveredCommand {
        label: label.into(),
        kind,
        detail: detail.into(),
        origin: None,
    }
}

fn update(w: &mut Workspace, generation: u64, event: PiEvent) -> Option<PiRequest> {
    w.finish_pi(PiUpdate { generation, event })
}

fn attached() -> (Workspace, u64, u64) {
    let mut w = Workspace::new(Document::from_text("source"));
    w.layout_panes(90, 24);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) =
        w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Open(None))))
    else {
        panic!("expected a local Pi launch request; no subprocess is started");
    };
    assert!(update(&mut w, generation, PiEvent::Ready).is_none());
    let info = || PiEvent::SessionInfo {
        id: None,
        name: None,
        thinking: None,
    };
    let Some(PiRequest::DiscoverCommands(request)) = update(&mut w, generation, info()) else {
        panic!("attachment should discover commands");
    };
    assert!(update(&mut w, generation, info()).is_none());
    (w, generation, request)
}

fn discovered(w: &mut Workspace, generation: u64, request: u64, rows: Vec<PiDiscoveredCommand>) {
    assert!(
        update(
            w,
            generation,
            PiEvent::Commands {
                request,
                result: Ok(rows)
            }
        )
        .is_none()
    );
}

fn draft(w: &mut Workspace, text: &str, cursor: usize) {
    w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Prompt)));
    assert!(w.document.is_pi_draft());
    assert!(w.handle(Input::Paste(text.into())).is_none());
    w.view.cursor = cursor;
}

fn keys(w: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        match w.handle(Input::Char(key)) {
            None | Some(Effect::PathCompletion(_)) => {}
            Some(Effect::Picker(request)) => assert!(w.finish_picker(request.run()).is_none()),
            _ => panic!("unexpected effect typing {key}"),
        }
    }
}

#[test]
fn pi_command_tab_consumes_a_standalone_model_prefix_as_its_own_undo_step() {
    use crate::{lsp::CompletionResponse, workspace::pi::PiModel};

    let (mut w, generation, request) = attached();
    draft(&mut w, "", 0);
    keys(&mut w, "/m");
    let Some(Effect::PathCompletion(path)) = w.handle(Input::Char('o')) else {
        panic!("a slash prefix should also request root paths");
    };
    assert_eq!(w.document.line(0), "/mo"); // Typing alone does not consume it.
    let revision = w.document.revision();
    assert!(matches!(
        w.handle(Input::Tab),
        Some(Effect::Pi(PiRequest::ListModels))
    ));
    assert_eq!(w.document.revision(), revision + 1);
    assert!(w.document.is_empty());
    assert_eq!(w.view.cursor, 0);
    assert_eq!(w.modal.mode(), Mode::Insert);

    // Late discovery/path replies cannot rebuild completion after acceptance.
    discovered(&mut w, generation, request, vec![]);
    assert!(!w.completion_pending(path.id()));
    w.finish_completion(CompletionResponse {
        id: path.id(),
        startup_retry: None,
        items: vec![],
    });
    let model = PiModel::parse(&serde_json::json!({"provider": "fixture", "id": "model"})).unwrap();
    update(
        &mut w,
        generation,
        PiEvent::Models(Ok((vec![model.clone()], None))),
    );
    assert!(matches!(
        w.handle(Input::Enter),
        Some(Effect::Pi(PiRequest::SetModel(selected))) if selected == model
    ));
    assert!(w.picker().is_none());
    assert!(w.completion_view().is_none());
    assert!(w.document.is_empty());

    keys(&mut w, "next");
    assert_eq!(w.document.line(0), "next");
    assert!(update(&mut w, generation, PiEvent::Model(Some(model))).is_none());
    assert_eq!(w.document.line(0), "next");
    w.handle(Input::Escape);
    keys(&mut w, "u");
    assert!(w.document.is_empty());
    keys(&mut w, "u");
    assert_eq!(w.document.line(0), "/mo");
    assert!(w.completion_view().is_none());
    w.handle(Input::Control('r'));
    assert!(w.document.is_empty());
    assert!(w.picker().is_none());
}

#[test]
fn pi_command_tab_consumes_standalone_prefixes_when_seeding_prompts() {
    for (prefix, seed) in [
        ("/new", "pinew"),
        ("/nam", "piname "),
        ("/comp", "picompact "),
    ] {
        let (mut w, _, _) = attached();
        draft(&mut w, prefix, prefix.len());
        w.handle(Input::Control(' '));
        assert!(w.handle(Input::Tab).is_none());
        assert_eq!(w.prompt().unwrap().text, seed);
        assert!(w.document.is_empty());
        w.handle(Input::Control('c'));
        keys(&mut w, "u");
        assert_eq!(w.document.line(0), prefix);
        assert!(w.prompt().is_none());
        assert!(w.completion_view().is_none());
    }
}

#[test]
fn pi_command_tab_does_not_consume_a_refused_action() {
    let (mut w, generation, _) = attached();
    assert!(update(&mut w, generation, PiEvent::Busy).is_none());
    for prefix in ["/mo", "/nam", "/think"] {
        let len = prefix.len();
        // Flush the old token without leaving the Insert-mode draft.
        w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Prompt)));
        w.handle(Input::Control('u'));
        w.handle(Input::Paste(prefix.into()));
        w.handle(Input::Control(' '));
        let revision = w.document.revision();
        assert!(w.handle(Input::Tab).is_none());
        assert!(w.message.contains("idle Pi session"));
        assert!(w.picker().is_none());
        assert!(w.prompt().is_none());
        assert_eq!(w.document.revision(), revision);
        assert_eq!(w.document.line(0), prefix);
        assert_eq!(w.view.cursor, len);
    }
}

#[test]
fn pi_command_resume_completion_is_not_cleared_again_by_an_older_send_ack() {
    let (mut w, generation, _) = attached();
    draft(&mut w, "/r", 2);
    // The incomplete spelling is literal when explicitly sent with Ctrl-y.
    let Some(Effect::Pi(PiRequest::Deliver(submission))) = w.handle(Input::Control('y')) else {
        panic!("expected a prompt");
    };
    assert_eq!(submission.message.text(), "/r");
    w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Prompt)));
    w.handle(Input::Control(' '));
    assert_eq!(w.completion_view().unwrap().items[0].label, "/resume");
    assert!(matches!(w.handle(Input::Tab), Some(Effect::Picker(_))));
    assert!(w.document.is_empty());
    let revision = w.document.revision();
    assert!(
        update(
            &mut w,
            generation,
            PiEvent::Delivered {
                id: submission.id,
                result: Ok(())
            }
        )
        .is_none()
    );
    assert_eq!(w.document.revision(), revision);
    w.handle(Input::Control('c')); // Dismiss the sessions picker, not the draft.
    assert!(w.document.is_pi_draft());
    w.handle(Input::Escape);
    keys(&mut w, "u");
    assert_eq!(w.document.line(0), "/r");
}

#[test]
fn pi_command_autocomplete_keeps_even_partial_drafts_while_opening_actions() {
    let (mut w, _, _) = attached();
    let text = "/mo keep this\nand this too";
    draft(&mut w, text, 3);
    let revision = w.document.revision();
    w.handle(Input::Control(' '));
    let menu = w.completion_view().unwrap();
    assert_eq!(menu.items[0].label, "/model");
    assert!(menu.items[0].kind == Kind::Pi(PiCommandKind::Action));
    assert!(w.pi_action_needs_fence(&Input::Tab));
    assert!(matches!(
        w.handle(Input::Tab),
        Some(Effect::Pi(PiRequest::ListModels))
    ));
    assert_eq!(w.picker().unwrap().title(), "Pi models");
    assert_eq!(w.document.revision(), revision);
    assert_eq!(w.document.snapshot().to_string(), text);
    assert_eq!(w.view.cursor, 3);
}

#[test]
fn pi_command_autocomplete_keeps_a_rich_span_even_if_its_text_is_the_prefix() {
    use crate::document::{ImageReference, RichPart, RichSpan, RichText};
    use std::sync::Arc;

    let (mut w, _, _) = attached();
    draft(&mut w, "", 0);
    let content = RichText::new(
        "/mo",
        vec![RichSpan {
            range: 0..3,
            part: RichPart::Image(ImageReference {
                label: "/mo".into(),
                bytes: Arc::from([1, 2, 3]),
                mime_type: "image/png".into(),
                filename: None,
                pixel_size: None,
            }),
        }],
    )
    .unwrap();
    w.document
        .replace_rich(0..0, content.clone(), 0, 3)
        .unwrap();
    w.view.cursor = 3;
    w.handle(Input::Control(' '));
    let revision = w.document.revision();
    assert!(matches!(
        w.handle(Input::Tab),
        Some(Effect::Pi(PiRequest::ListModels))
    ));
    assert_eq!(w.document.revision(), revision);
    assert_eq!(w.document.rich_content(), content);
}

#[test]
fn pi_command_tab_inserts_literal_resources_instead_of_consuming_the_token() {
    for (prefix, label, kind) in [
        ("/skill:rev", "/skill:review", PiCommandKind::Skill),
        ("/check", "/check-tests", PiCommandKind::Template),
        ("/extra", "/extra-notes", PiCommandKind::Extension),
    ] {
        let (mut w, generation, request) = attached();
        discovered(
            &mut w,
            generation,
            request,
            vec![fixture(label, kind, "Fixture")],
        );
        draft(&mut w, prefix, prefix.len());
        w.handle(Input::Control(' '));
        assert_eq!(w.completion_view().unwrap().items[0].label, label);
        assert!(w.handle(Input::Tab).is_none());
        assert_eq!(w.document.line(0), label);
        assert!(w.picker().is_none());
        assert!(w.prompt().is_none());
    }
}

#[test]
fn pi_command_inline_selection_replaces_only_the_token_and_send_is_explicit() {
    let (mut w, generation, request) = attached();
    let text = "Use /skill:rev and keep π";
    let prefix = "Use /skill:rev";
    draft(&mut w, text, prefix.len());
    assert!(w.handle(Input::Control(' ')).is_none());
    assert!(w.completion_view().is_none());
    // Discovery completes while the user is still in the same inline context.
    discovered(
        &mut w,
        generation,
        request,
        vec![fixture(
            "/skill:review",
            PiCommandKind::Skill,
            "Review source",
        )],
    );
    let menu = w.completion_view().unwrap();
    assert_eq!(menu.items.len(), 1);
    assert!(menu.items[0].kind == Kind::Pi(PiCommandKind::Skill));
    assert!(!w.pi_action_needs_fence(&Input::Tab));
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(
        w.document.snapshot().to_string(),
        "Use /skill:review and keep π"
    );
    assert!(w.handle(Input::Enter).is_none());
    let composed = "Use /skill:review\n and keep π";
    assert_eq!(w.document.snapshot().to_string(), composed);
    assert!(
        matches!(w.handle(Input::Control('y')), Some(Effect::Pi(PiRequest::Deliver(submission))) if submission.message.text() == composed)
    );
}

#[test]
fn pi_command_menu_can_accept_absolute_paths_without_replacing_the_slash() {
    use crate::{lsp::CompletionResponse, workspace::completion::Candidate};

    let (mut w, _, _) = attached();
    draft(&mut w, "", 0);
    let Some(Effect::PathCompletion(path)) = w.handle(Input::Char('/')) else {
        panic!("a leading slash should also offer absolute paths");
    };
    assert!(
        w.completion_view()
            .unwrap()
            .items
            .iter()
            .all(|item| item.kind == Kind::Pi(PiCommandKind::Action))
    );
    // Use a fake root entry rather than depending on the machine's filesystem.
    w.finish_completion(CompletionResponse {
        id: path.id(),
        startup_retry: None,
        items: vec![Candidate {
            kind: Kind::Folder,
            label: "root-fixture/".into(),
            filter: "root-fixture/".into(),
            replacement: "root-fixture/".into(),
            start: 1,
            suffix: None,
            detail: None,
            call: None,
            documentation: None,
            import: None,
        }],
    });
    let menu = w.completion_view().unwrap();
    assert_eq!(menu.items.last().unwrap().label, "/root-fixture/");
    assert!(menu.items.last().unwrap().kind == Kind::Folder);
    w.handle(Input::Up);
    assert!(!w.pi_action_needs_fence(&Input::Tab));
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.document.line(0), "/root-fixture/");
}

#[test]
fn pi_command_picker_refresh_preserves_query_and_selected_label() {
    let (mut w, generation, request) = attached();
    discovered(
        &mut w,
        generation,
        request,
        vec![
            fixture("/skill:alpha", PiCommandKind::Skill, "check source"),
            fixture("/skill:omega", PiCommandKind::Skill, "check source"),
        ],
    );
    w.handle(Input::Control('c')); // transcript
    assert!(!w.document.is_pi_draft());
    keys(&mut w, "  /");
    keys(&mut w, "check source");
    assert!(w.handle(Input::Down).is_none());
    let picker = w.picker().unwrap();
    assert_eq!(picker.label(picker.selection()), Some("/skill:omega"));
    let Some(Effect::Pi(PiRequest::DiscoverCommands(refresh))) = w.handle(Input::Control('f'))
    else {
        panic!("Ctrl-f refreshes discovery, not the session scope or filter");
    };
    assert!(w.handle(Input::Control('f')).is_none());
    discovered(
        &mut w,
        generation - 1,
        refresh,
        vec![fixture(
            "/wrong-generation",
            PiCommandKind::Extension,
            "check source",
        )],
    );
    discovered(
        &mut w,
        generation,
        request,
        vec![fixture(
            "/wrong-request",
            PiCommandKind::Extension,
            "check source",
        )],
    );
    let picker = w.picker().unwrap();
    assert_eq!(picker.label(picker.selection()), Some("/skill:omega"));
    discovered(
        &mut w,
        generation,
        refresh,
        vec![
            fixture("/skill:new", PiCommandKind::Skill, "check source"),
            fixture("/skill:omega", PiCommandKind::Skill, "check source"),
            fixture("/fork", PiCommandKind::Extension, "check source"),
        ],
    );
    let picker = w.picker().unwrap();
    assert_eq!(picker.len(), 2);
    assert_eq!(picker.label(picker.selection()), Some("/skill:omega"));
    assert!(w.picker_accepts_synchronously(&Input::Enter));
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.document.is_pi_draft());
    assert_eq!(w.document.line(0), "/skill:omega ");
}

#[test]
fn pi_command_picker_uses_modals_but_never_submits_or_replaces_the_draft() {
    let (mut w, generation, request) = attached();
    discovered(
        &mut w,
        generation,
        request,
        vec![fixture(
            "/check-tests",
            PiCommandKind::Template,
            "repair fixtures",
        )],
    );
    let original = "keep this draft";
    draft(&mut w, original, 5);
    w.handle(Input::Escape);
    keys(&mut w, ":picommands");
    assert!(w.handle(Input::Enter).is_none());
    keys(&mut w, "/compact");
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.prompt().unwrap().text, "picompact ");
    assert_eq!(w.document.line(0), original);
    w.handle(Input::Control('c'));
    keys(&mut w, "  /");
    keys(&mut w, "repair fixtures");
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.document.line(0), "/check-tests keep this draft");
    w.handle(Input::Escape);
    assert!(w.handle(Input::Char('u')).is_none());
    assert_eq!(w.document.line(0), original);
}

#[test]
fn pi_command_picker_leaves_a_standalone_prefix_in_the_draft() {
    let (mut w, _, _) = attached();
    draft(&mut w, "/mo", 3);
    w.handle(Input::Escape);
    let revision = w.document.revision();
    keys(&mut w, "  /");
    keys(&mut w, "/model");
    assert!(matches!(
        w.handle(Input::Enter),
        Some(Effect::Pi(PiRequest::ListModels))
    ));
    assert_eq!(w.document.revision(), revision);
    assert_eq!(w.document.line(0), "/mo");
}

#[test]
fn pi_command_explicit_submit_routes_only_supported_terminal_actions() {
    let (mut w, _, _) = attached();
    draft(&mut w, "/new", 4);
    assert!(w.pi_action_needs_fence(&Input::Control('y')));
    assert!(w.handle(Input::Control('g')).is_none());
    assert!(w.prompt().is_none());
    assert!(w.handle(Input::Control('y')).is_none());
    assert_eq!(w.prompt().unwrap().text, "pinew");
    assert_eq!(w.document.line(0), "/new");
    w.handle(Input::Control('c'));
    w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Prompt)));
    w.handle(Input::Control('u'));
    w.handle(Input::Paste("/tree".into()));
    assert_eq!(w.document.line(0), "/tree");
    assert!(w.handle(Input::Control('y')).is_none());
    assert!(w.message.contains("native Pi terminal action"));
    assert_eq!(w.document.line(0), "/tree");
}

#[test]
fn pi_command_picker_cannot_apply_a_choice_to_a_new_session_in_the_same_process() {
    let (mut w, generation, request) = attached();
    discovered(
        &mut w,
        generation,
        request,
        vec![fixture("/check-tests", PiCommandKind::Template, "Tests")],
    );
    let epoch = w.pi_command_epoch().unwrap();
    // A native new_session keeps the subprocess but replaces the conversation.
    w.pi.selection_epoch += 1;
    assert!(w.select_pi_command(epoch, "/model").is_none());
    assert!(w.picker().is_none());
    assert!(w.message.contains("session changed"));
    assert!(!w.pi_command_rows().any(|row| row.label == "/check-tests"));
}
