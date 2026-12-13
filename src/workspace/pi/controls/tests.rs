use std::{path::Path, process::Stdio, time::Duration};

use tokio::{process::Command, sync::mpsc, time::timeout};

use super::{PiControl, PiEvent, PiModel, PiThinkingLevels, available_levels, json};
use crate::{
    document::Document,
    editing::{Input, Mode},
    workspace::{Effect, PiAction, PiRequest, PiUpdate, Workspace, pi::run_child},
};

mod display;

fn keys(workspace: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x03' => Input::Control('c'),
            '\x19' => Input::Control('y'),
            key => Input::Char(key),
        };
        if let Some(next) = workspace.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn open_pi() -> (Workspace, u64) {
    let mut workspace = Workspace::new(Document::from_text("source"));
    workspace.layout_panes(72, 24);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut workspace, ":pi\n") else {
        panic!("expected Pi attachment");
    };
    (workspace, generation)
}

fn update(workspace: &mut Workspace, generation: u64, event: PiEvent) -> Option<PiRequest> {
    workspace.finish_pi(PiUpdate { generation, event })
}

fn control_action(effect: Option<Effect>) -> PiAction {
    match effect {
        Some(Effect::Pi(PiRequest::Control(control))) => PiAction::Control(control),
        Some(Effect::Pi(PiRequest::Name(name))) => PiAction::Name(name),
        Some(Effect::Pi(PiRequest::ListModels)) => PiAction::ListModels,
        Some(Effect::Pi(PiRequest::SetModel(model))) => PiAction::SetModel(model),
        _ => panic!("expected Pi settings request"),
    }
}

async fn ready(
    workspace: &mut Workspace,
    updates: &mut mpsc::Receiver<PiUpdate>,
    actions: &mpsc::Sender<PiAction>,
) {
    timeout(Duration::from_secs(3), async {
        loop {
            let update = updates.recv().await.expect("fake Pi disconnected");
            let ready = matches!(update.event, PiEvent::Ready);
            match workspace.finish_pi(update) {
                Some(PiRequest::DiscoverCommands(request)) => {
                    actions
                        .send(PiAction::DiscoverCommands(request))
                        .await
                        .unwrap();
                }
                None => {}
                _ => panic!("unexpected Pi request while updating settings"),
            }
            if ready {
                return;
            }
        }
    })
    .await
    .expect("fake Pi timed out");
}

#[tokio::test]
async fn actions_set_cycle_rename_and_start_fresh_without_sending_the_draft() {
    let root = tempfile::tempdir().unwrap();
    let original_file = root.path().join("existing.jsonl");
    let native_history = concat!(
        r#"{"type":"session","id":"existing"}"#,
        "\n",
        r#"{"type":"message","id":"user","message":{"role":"user","content":"accepted old prompt","timestamp":1}}"#,
        "\n",
    );
    std::fs::write(&original_file, native_history).unwrap();
    let (mut w, generation) = open_pi();
    let child = Command::new("python3")
        .args(["-I", "-S", "-c", include_str!("mock_rpc.py")])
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
    assert_eq!(w.pi_model().unwrap().label(), "fixture/thinker");
    assert_eq!(w.pi_thinking(), Some("low"));
    keys(&mut w, "\x03");
    assert!(
        w.document
            .snapshot()
            .to_string()
            .contains("accepted old prompt")
    );
    keys(&mut w, "  ipending text\x1b");
    let draft = w.active_document_id();

    let action = control_action(keys(&mut w, "  h"));
    assert!(matches!(action, PiAction::Control(PiControl::ListThinking)));
    actions.send(action).await.unwrap();
    ready(&mut w, &mut events, &actions).await;
    let picker = w.picker().unwrap();
    assert_eq!(picker.title(), "Pi thinking");
    assert_eq!(picker.candidate_count(), 3);
    assert_eq!(picker.label(picker.selection()), Some("low"));
    w.handle(Input::Down);
    let action = control_action(w.handle(Input::Enter));
    assert!(
        matches!(&action, PiAction::Control(PiControl::SetThinking { level, .. }) if level == "max")
    );
    actions.send(action).await.unwrap();
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(
        w.pi_thinking(),
        Some("low"),
        "the requested level is not authoritative"
    );

    actions
        .send(control_action(keys(&mut w, "  H")))
        .await
        .unwrap();
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(w.pi_thinking(), Some("max"));
    actions
        .send(control_action(keys(&mut w, "  M")))
        .await
        .unwrap();
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(w.pi_model().unwrap().label(), "fixture/next");
    assert_eq!(w.pi_thinking(), Some("off"));
    actions
        .send(control_action(keys(&mut w, "  m")))
        .await
        .unwrap();
    ready(&mut w, &mut events, &actions).await;
    let picker = w.picker().unwrap();
    assert_eq!(picker.label(picker.selection()), Some("fixture/next"));
    w.handle(Input::Down);
    actions
        .send(control_action(w.handle(Input::Enter)))
        .await
        .unwrap();
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(w.pi_model().unwrap().label(), "fixture/thinker");
    assert_eq!(w.pi_thinking(), Some("low"));

    assert!(keys(&mut w, "  N").is_none());
    let name = w.prompt().unwrap();
    assert_eq!(
        (name.prefix, name.text, name.mode, name.cursor),
        (':', "piname ", Mode::Insert, 7)
    );
    assert!(keys(&mut w, "Release planning").is_none());
    actions
        .send(control_action(w.handle(Input::Enter)))
        .await
        .unwrap();
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(w.pi_session_name(), Some("Release planning"));
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.document.snapshot().to_string(), "pending text");

    actions
        .send(control_action(keys(&mut w, "  n")))
        .await
        .unwrap();
    assert!(
        keys(&mut w, "\x19").is_none(),
        "cannot send while switching"
    );
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(w.document.snapshot().to_string(), "pending text");
    assert_eq!(w.pi_session_name(), Some("Release planning"));

    actions
        .send(control_action(keys(&mut w, ":pinew\n")))
        .await
        .unwrap();
    assert!(keys(&mut w, "a!\x1b").is_none());
    ready(&mut w, &mut events, &actions).await;
    assert_eq!(w.active_document_id(), draft);
    assert_eq!(w.pane_count(), 2);
    assert!(w.document.is_empty());
    assert_eq!(w.pi_session_name(), None);
    assert_eq!(
        w.active_pi_session_path(),
        Some(root.path().join("fresh.jsonl").as_path())
    );
    keys(&mut w, "u\x03");
    assert!(
        !w.document
            .snapshot()
            .to_string()
            .contains("accepted old prompt")
    );
    assert_eq!(
        std::fs::read_to_string(&original_file).unwrap(),
        native_history
    );
    actions.send(PiAction::Shutdown).await.unwrap();
    assert!(
        timeout(Duration::from_secs(7), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_none()
    );

    let resume = format!(":pi {}\n", original_file.display());
    let Some(Effect::Pi(PiRequest::Switch(resume))) = keys(&mut w, &resume) else {
        panic!("expected original session resume");
    };
    let Some(PiRequest::Open {
        generation,
        session: Some(path),
        ..
    }) = update(&mut w, generation, PiEvent::SwitchClosed(resume))
    else {
        panic!("expected to attach to the original session");
    };
    assert_eq!(Path::new(&path), original_file);
    keys(&mut w, "  p");
    assert!(
        w.document.is_empty(),
        "a requested path is not a verified attachment"
    );
    update(
        &mut w,
        generation,
        PiEvent::SessionSaved(crate::workspace::PiSavedSession {
            path: original_file,
            id: "existing".into(),
        }),
    );
    assert_eq!(w.document.snapshot().to_string(), "pending text!");
}

#[test]
fn unpersisted_draft_is_recoverable_without_becoming_the_next_draft() {
    let (mut w, generation) = open_pi();
    update(&mut w, generation, PiEvent::Ready);
    keys(&mut w, "iNever sent\x1b");
    assert!(matches!(
        control_action(keys(&mut w, "  n")),
        PiAction::Control(PiControl::New)
    ));
    assert!(keys(&mut w, ":health").is_none());
    update(&mut w, generation, PiEvent::FreshSession);
    update(&mut w, generation, PiEvent::Ready);
    assert_eq!(w.prompt().unwrap().text, "health");
    assert!(w.document.is_empty());
    let mut recovered = w.pi_queue_rows();
    assert_eq!(recovered.next().unwrap().value.text(), "Never sent");
    assert!(recovered.next().is_none());
}

#[test]
fn thinking_choices_stale_after_model_changes_and_controls_refuse_busy_pi() {
    let (mut w, generation) = open_pi();
    update(&mut w, generation, PiEvent::Busy);
    for sequence in ["  h", "  H", "  M", "  n", "  N", ":pinew\n"] {
        assert!(keys(&mut w, sequence).is_none());
        assert!(w.prompt().is_none() && w.picker().is_none());
    }
    update(&mut w, generation, PiEvent::Ready);
    assert!(matches!(
        control_action(keys(&mut w, "  h")),
        PiAction::Control(PiControl::ListThinking)
    ));
    update(
        &mut w,
        generation,
        PiEvent::ThinkingLevels(Ok(PiThinkingLevels {
            levels: vec!["off".into(), "max".into()],
            current: Some("off".into()),
        })),
    );
    let changed = PiModel::parse(&json!({"provider":"fixture", "id":"changed"})).unwrap();
    update(&mut w, generation, PiEvent::Model(Some(changed)));
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.message.contains("thinking level unchanged"));
}

#[test]
fn returned_levels_are_ordered_bounded_and_not_inferred_from_the_model_name() {
    assert_eq!(
        available_levels(&json!({"levels":["off", "max", "future-mode", "max"]})).unwrap(),
        ["off", "max", "future-mode"]
    );
    assert!(available_levels(&json!({"levels":["off", "malformed\nlevel"]})).is_err());
    assert!(available_levels(&json!({"levels": vec!["low"; 33]})).is_err());
}
