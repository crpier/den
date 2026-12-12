use std::io::Write;

use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

use crate::{
    document::Document,
    editing::Input,
    terminal_ui::render,
    workspace::{Effect, PiEvent, PiRequest, PiUpdate, Workspace},
};

fn command(workspace: &mut Workspace, command: &str) -> Option<Effect> {
    workspace.handle(Input::Char(':'));
    workspace.handle(Input::Paste(command.into()));
    workspace.handle(Input::Enter)
}

fn started() -> (Workspace, u64) {
    let mut workspace = Workspace::new(Document::from_text("source"));
    workspace.layout_panes(112, 33);
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = command(&mut workspace, "pi") else {
        panic!("expected a Pi session");
    };
    update(&mut workspace, generation, PiEvent::Ready);
    (workspace, generation)
}

fn update(workspace: &mut Workspace, generation: u64, event: PiEvent) -> Option<PiRequest> {
    workspace.finish_pi(PiUpdate { generation, event })
}

fn draw(workspace: &mut Workspace, width: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, 33)).unwrap();
    terminal.draw(|frame| render(frame, workspace)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn pi_history_progress_follows_the_pending_read_and_is_not_feedback() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("history.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    writeln!(
        file,
        "{}",
        json!({"type":"session", "version":3, "id":"test", "cwd":temp.path()})
    )
    .unwrap();
    for id in 0_u32..50 {
        let parent = id.checked_sub(1).map(|id| id.to_string());
        writeln!(
            file,
            "{}",
            json!({"type":"message", "id":id.to_string(), "parentId":parent,
            "message":{"role":"user", "content":format!("Saved turn {id}")}})
        )
        .unwrap();
    }
    let (mut workspace, generation) = started();
    update(
        &mut workspace,
        generation,
        PiEvent::SessionWorkingDirectory(temp.path().to_owned()),
    );
    update(&mut workspace, generation, PiEvent::SessionFile(path));

    // Finish the first read without a frame between starting and completing it.
    let Some(Effect::PiHistory(read)) = command(&mut workspace, "pihistory") else {
        panic!("expected saved history read: {}", workspace.message);
    };
    let Some(PiRequest::HistoryLeaf { request, since }) = workspace.finish_pi_history(read.run())
    else {
        panic!("expected saved history leaf verification");
    };
    update(
        &mut workspace,
        generation,
        PiEvent::HistoryLeaf {
            request,
            result: Ok(Some(since)),
        },
    );
    let first = workspace.next_pi_history_page().unwrap();
    workspace.finish_pi_history(first.run());
    let finished = draw(&mut workspace, 112);
    assert!(
        finished.iter().any(|row| row.contains("Pi history")),
        "{finished:?}"
    );
    assert!(!finished.iter().any(|row| row.contains("Esc cancels")));
    assert!(workspace.take_feedback().is_empty());

    let Some(Effect::PiHistory(older)) = command(&mut workspace, "pihistory older") else {
        panic!("expected older saved page");
    };
    let pending = draw(&mut workspace, 112);
    assert!(
        pending
            .last()
            .unwrap()
            .contains("Reading saved Pi history… · Esc cancels"),
        "{pending:?}"
    );
    assert!(!pending[..32].iter().any(|row| row.contains("Esc cancels")));
    let narrow = draw(&mut workspace, 36);
    assert!(narrow.last().unwrap().contains("Esc cancels"), "{narrow:?}");
    assert!(workspace.take_feedback().is_empty());

    let Some(Effect::PiHistory(replacement)) = command(&mut workspace, "pihistory older") else {
        panic!("expected a replacement read");
    };
    // An obsolete read completes after the replacement starts, without hiding its hint.
    workspace.finish_pi_history(older.run());
    assert!(
        draw(&mut workspace, 112)
            .last()
            .unwrap()
            .contains("Esc cancels")
    );
    workspace.handle(Input::Escape);
    let canceled = workspace.take_feedback();
    assert_eq!(canceled, "Pi history read canceled");
    workspace.finish_pi_history(replacement.run());
    assert!(
        !draw(&mut workspace, 112)
            .last()
            .unwrap()
            .contains("Esc cancels")
    );
    assert!(workspace.take_feedback().is_empty());

    let Some(Effect::PiHistory(older)) = command(&mut workspace, "pihistory older") else {
        panic!("expected a retry for the older page");
    };
    workspace.finish_pi_history(older.run());
    let Some(Effect::PiHistory(newer)) = command(&mut workspace, "pihistory newer") else {
        panic!("expected a return to the newest page");
    };
    workspace.finish_pi_history(newer.run());
    assert!(
        !draw(&mut workspace, 112)
            .last()
            .unwrap()
            .contains("Esc cancels")
    );
    assert!(workspace.take_feedback().is_empty());

    command(&mut workspace, "pihistory live");
    let Some(Effect::PiHistory(read)) = command(&mut workspace, "pihistory") else {
        panic!("expected a fresh read from live");
    };
    let Some(PiRequest::HistoryLeaf { request, .. }) = workspace.finish_pi_history(read.run())
    else {
        panic!("expected leaf verification");
    };
    update(
        &mut workspace,
        generation,
        PiEvent::HistoryLeaf {
            request,
            result: Err("fixture read failure".into()),
        },
    );
    assert!(
        !draw(&mut workspace, 112)
            .last()
            .unwrap()
            .contains("Esc cancels")
    );
    assert!(workspace.take_feedback().contains("fixture read failure"));
    command(&mut workspace, "messages");
    let report = draw(&mut workspace, 112).join("\n");
    assert!(report.contains("fixture read failure"));
    assert!(!report.contains("Reading saved Pi history"));
}

#[test]
fn pi_switch_progress_retires_on_resume_or_refusal_without_a_toast() {
    let (mut workspace, generation) = started();
    let Some(Effect::Pi(PiRequest::Switch(_))) = command(&mut workspace, "pi unavailable") else {
        panic!("expected a switch request");
    };
    let switching = draw(&mut workspace, 112);
    assert!(switching.last().unwrap().contains("Switching"));
    assert!(!switching[..32].iter().any(|row| row.contains("Switching")));
    assert!(workspace.take_feedback().is_empty());
    update(
        &mut workspace,
        generation,
        PiEvent::SwitchRefused {
            reason: "Session unavailable".into(),
            busy: false,
        },
    );
    assert!(
        !draw(&mut workspace, 112)
            .last()
            .unwrap()
            .contains("Switching")
    );
    assert_eq!(workspace.take_feedback(), "Session unavailable");

    let Some(Effect::Pi(PiRequest::Switch(target))) = command(&mut workspace, "pi available")
    else {
        panic!("expected another switch request");
    };
    let Some(PiRequest::Open {
        generation: next, ..
    }) = update(&mut workspace, generation, PiEvent::SwitchClosed(target))
    else {
        panic!("expected to resume the target after close");
    };
    update(
        &mut workspace,
        generation,
        PiEvent::Ended(Some("stale".into())),
    );
    update(&mut workspace, next, PiEvent::Ready);
    assert!(
        !draw(&mut workspace, 112)
            .iter()
            .any(|row| row.contains("Switching"))
    );
    assert!(workspace.take_feedback().is_empty());
    command(&mut workspace, "messages");
    let report = draw(&mut workspace, 112).join("\n");
    assert!(report.contains("Session unavailable"));
    assert!(!report.contains("Switching"));
}

#[test]
fn pi_compaction_distinguishes_queue_from_idle_and_records_one_result_per_attempt() {
    let (mut workspace, generation) = started();
    let cases = [
        (
            false,
            Err("Already compacted"),
            "Compaction: Already compacted",
        ),
        (
            true,
            Err("Provider refused this summary"),
            "Compaction: Provider refused this summary",
        ),
        (false, Err("Canceled"), "Compaction: Canceled"),
        (false, Ok(()), "Pi compacted the conversation"),
    ];
    for (queued, result, text) in cases {
        let check = if queued {
            update(&mut workspace, generation, PiEvent::Busy);
            assert!(command(&mut workspace, "picompact").is_none());
            assert!(
                draw(&mut workspace, 112)
                    .last()
                    .unwrap()
                    .contains("Compact queued")
            );
            update(&mut workspace, generation, PiEvent::Ready)
        } else {
            let Some(Effect::Pi(check)) = command(&mut workspace, "picompact") else {
                panic!("expected idle compaction preflight");
            };
            Some(check)
        };
        let Some(PiRequest::CompactCheck { id, .. }) = check else {
            panic!("expected compaction preflight");
        };
        assert!(
            draw(&mut workspace, 112)
                .last()
                .unwrap()
                .contains("Checking compaction…")
        );
        assert!(workspace.take_feedback().is_empty());
        assert!(workspace.take_pi_compaction_toast().is_none());
        assert!(matches!(
            update(
                &mut workspace,
                generation,
                PiEvent::CompactChecked {
                    id,
                    result: Ok(false)
                }
            ),
            Some(PiRequest::Compact { .. })
        ));
        assert!(
            draw(&mut workspace, 112)
                .last()
                .unwrap()
                .contains("Compacting")
        );
        if result == Err("Canceled") {
            assert!(matches!(
                command(&mut workspace, "piabort"),
                Some(Effect::Pi(PiRequest::Abort))
            ));
        }
        update(
            &mut workspace,
            generation,
            PiEvent::CompactFinished {
                id,
                result: result.map_err(str::to_owned),
            },
        );
        update(&mut workspace, generation, PiEvent::Ready);
        let status = draw(&mut workspace, 112).pop().unwrap();
        assert!(status.contains(text), "{status}");
        assert!(!status.contains("Compact queued") && !status.contains("Compacting"));
        assert!(workspace.take_feedback().is_empty());
        assert_eq!(workspace.take_pi_compaction_toast().as_deref(), Some(text));
        assert!(workspace.take_pi_compaction_toast().is_none());
    }
    command(&mut workspace, "messages");
    let report = draw(&mut workspace, 112).join("\n");
    for (_, _, text) in cases {
        assert_eq!(report.matches(text).count(), 1, "{report}");
    }
    assert!(!report.contains("queued") && !report.contains("Checking"));
}
