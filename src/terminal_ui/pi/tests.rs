use ratatui::{Terminal, backend::TestBackend};

use super::*;
use crate::{
    document::Document,
    editing::Input,
    workspace::{Effect, PiAnswer, PiEvent, PiQuestion, PiQuestionKind, PiRequest, PiUpdate},
};

fn ask(kind: PiQuestionKind) -> Workspace {
    let mut workspace = Workspace::new(Document::from_text("Source"));
    workspace.layout_panes(80, 24);
    workspace.handle(Input::Char(' '));
    workspace.handle(Input::Char(' '));
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = workspace.handle(Input::Char('p'))
    else {
        panic!("expected Pi to open")
    };
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Question(PiQuestion {
            sequence: 0,
            title: "Extension question".into(),
            kind,
        }),
    });
    workspace
}

fn draw(terminal: &mut Terminal<TestBackend>, workspace: &mut Workspace) -> String {
    terminal
        .draw(|frame| {
            let area = frame.area();
            workspace.begin_confirmation_frame(area.width, area.height);
            let (rect, _) = paint_question(frame, area, workspace, &Theme::MACCHIATO);
            assert!(rect.is_some_and(|rect| rect.intersection(area) == rect));
        })
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn narrow_fold_keeps_source_identity_and_selection_visible() {
    let area = Rect::new(0, 0, 16, 1);
    let mut buffer = Buffer::empty(area);
    let theme = &Theme::MACCHIATO;
    paint_annotation_row(
        &mut buffer,
        area,
        "/long/source/path/main.rs:11",
        true,
        theme,
    );
    let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
    assert!(text.starts_with("▸ "));
    assert!(text.contains("main.rs:11"));
    assert_eq!(buffer[(0, 0)].fg, theme.syntax.operator.into());
    assert_eq!(buffer[(2, 0)].bg, theme.selection.into());
}

#[test]
fn narrow_pi_reply_uses_the_editor_painter_and_keeps_actions_in_view() {
    let mut workspace = ask(PiQuestionKind::Editor {
        prefill: "first line\nsecond line".into(),
    });
    let mut terminal = Terminal::new(TestBackend::new(29, 7)).unwrap();
    let text = draw(&mut terminal, &mut workspace);
    assert!(text.contains("first line"));
    assert!(text.contains("second line"));
    assert!(text.contains("Ctrl-y · Ctrl-c"));
    assert!(
        workspace.document.is_empty(),
        "the draft underneath is not the reply editor"
    );
}

#[test]
fn narrow_pi_confirmation_scrolls_details_without_losing_actions() {
    let mut workspace = ask(PiQuestionKind::Confirm {
        message: "Read these several lines before deciding. The very last word is Details.".into(),
    });
    let mut terminal = Terminal::new(TestBackend::new(21, 5)).unwrap();
    let first = draw(&mut terminal, &mut workspace);
    assert!(first.contains("y/n Esc · ↑↓"));
    assert!(!first.contains("Details."));
    for _ in 0..10 {
        workspace.handle(Input::Down);
    }
    let last = draw(&mut terminal, &mut workspace);
    assert!(last.contains("Details."));
    assert!(last.contains("y/n Esc · ↑↓"));
    let Some(Effect::Pi(PiRequest::Reply(reply))) = workspace.handle(Input::Char('n')) else {
        panic!("expected a reply after scrolling");
    };
    assert_eq!(reply.answer, PiAnswer::Confirmed(false));
}
