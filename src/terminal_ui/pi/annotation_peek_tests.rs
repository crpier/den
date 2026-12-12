use ratatui::{Terminal, backend::TestBackend};

use super::*;
use crate::{
    document::Document,
    editing::Input,
    terminal_ui::render_with_theme,
    workspace::{Effect, PiEvent, PiRequest, PiUpdate, SearchWorker},
};

fn key(workspace: &mut Workspace, input: Input) {
    assert!(workspace.handle(input).is_none());
}

fn keys(workspace: &mut Workspace, text: &str) {
    for ch in text.chars() {
        key(workspace, Input::Char(ch));
    }
}

fn peek(text: &str) -> Workspace {
    let mut workspace = Workspace::new(Document::from_text(text));
    workspace.layout_panes(64, 24);
    keys(&mut workspace, ":pi");
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = workspace.handle(Input::Enter)
    else {
        panic!("expected a Pi open request");
    };
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    keys(&mut workspace, "gTggVG pa:pi");
    key(&mut workspace, Input::Enter);
    keys(&mut workspace, "ggK");
    assert!(!workspace.pi_annotation_overlay().unwrap().1);
    workspace
}

fn draw(terminal: &mut Terminal<TestBackend>, workspace: &mut Workspace) -> Position {
    terminal
        .draw(|frame| render_with_theme(frame, workspace, &Theme::MACCHIATO))
        .unwrap();
    terminal.get_cursor_position().unwrap()
}

#[test]
fn annotation_peek_caret_moves_over_wraps_and_scrolls_in_a_narrow_overlay() {
    let text = format!(
        "{}\n{}",
        "Alpha beta gamma delta. ".repeat(4),
        "More text\n".repeat(16)
    );
    let mut workspace = peek(&text);
    let before = workspace.document.rich_content();
    let draft_caret = workspace.view.cursor;
    let mut terminal = Terminal::new(TestBackend::new(29, 11)).unwrap();
    let first = draw(&mut terminal, &mut workspace);
    assert_eq!(terminal.backend().buffer()[first].symbol(), "A");

    keys(&mut workspace, "j");
    let wrapped = draw(&mut terminal, &mut workspace);
    let (_, _, editor) = workspace.pi_annotation_overlay().unwrap();
    assert_eq!(editor.cursor_line(), 0, "j follows wrapped screen rows");
    assert_eq!(wrapped.y, first.y + 1);
    assert!(editor.view.cursor > 0);
    for _ in 0..2 {
        key(&mut workspace, Input::Control('f'));
    }
    let scrolled = draw(&mut terminal, &mut workspace);
    let (_, editing, editor) = workspace.pi_annotation_overlay().unwrap();
    assert!(!editing);
    assert!(editor.view.top_line > 0);
    assert_eq!(terminal.backend().buffer()[scrolled].symbol(), "M");

    key(&mut workspace, Input::Escape);
    assert!(workspace.pi_annotation_overlay().is_none());
    assert_eq!(workspace.view.cursor, draft_caret);
    assert_eq!(workspace.document.rich_content(), before);
}

#[test]
fn annotation_peek_fences_edits_and_send_keys_without_discarding_its_caret() {
    let text = "first line\nsecond line";
    let mut workspace = peek(text);
    let before = workspace.document.rich_content();
    keys(&mut workspace, "jddxrKpu.");
    let (_, editing, editor) = workspace.pi_annotation_overlay().unwrap();
    assert!(
        !editing,
        "K is the replacement character in rK, not a mode switch"
    );
    assert_eq!(editor.cursor_line(), 1);
    for denied in ["i", "2C", "vc"] {
        keys(&mut workspace, denied);
        assert!(
            workspace
                .pi_annotation_overlay()
                .unwrap()
                .2
                .modal
                .rejecting_insert()
        );
        keys(&mut workspace, "KddG");
        key(&mut workspace, Input::Paste("never insert this".into()));
        key(&mut workspace, Input::Enter);
        for control in ['y', 'g', '\r'] {
            key(&mut workspace, Input::Control(control));
        }
        let (_, editing, editor) = workspace.pi_annotation_overlay().unwrap();
        assert!(!editing);
        assert_eq!(editor.cursor_line(), 1);
        assert_eq!(editor.document.snapshot().to_string(), text);
        key(&mut workspace, Input::Escape);
    }
    assert_eq!(workspace.document.rich_content(), before);
    key(&mut workspace, Input::Control('c'));
    assert!(workspace.pi_annotation_overlay().is_none());
    assert_eq!(workspace.document.rich_content(), before);
}

#[test]
fn annotation_peek_search_and_visual_yank_stay_local_until_edit_is_enabled() {
    let mut workspace = peek("alpha Key\nbeta Key\ntail");
    let before = workspace.document.rich_content();
    let mut search = SearchWorker::default();
    keys(&mut workspace, "/");
    let _ = workspace.handle(Input::Char('K'));
    let Some(Effect::Search(request)) = workspace.handle(Input::Paste("ey".into())) else {
        panic!("expected a local search request");
    };
    workspace.finish_search(search.run(request));
    key(&mut workspace, Input::Enter);
    keys(&mut workspace, "n");
    let (_, editing, editor) = workspace.pi_annotation_overlay().unwrap();
    assert!(!editing, "K in a search query never enables editing");
    assert_eq!(editor.cursor_line(), 1);
    assert_eq!(editor.cursor_column(), 5);

    keys(&mut workspace, "vl");
    let mut terminal = Terminal::new(TestBackend::new(64, 24)).unwrap();
    let caret = draw(&mut terminal, &mut workspace);
    assert_eq!(terminal.backend().buffer()[caret].symbol(), "e");
    assert_eq!(
        terminal.backend().buffer()[caret].bg,
        Theme::MACCHIATO.selection.into()
    );
    keys(&mut workspace, "\"ay");
    assert_eq!(workspace.document.rich_content(), before);

    let (_, _, editor) = workspace.pi_annotation_overlay().unwrap();
    let position = editor.view.cursor;
    keys(&mut workspace, "K");
    let (_, editing, editor) = workspace.pi_annotation_overlay().unwrap();
    assert!(editing);
    assert_eq!(editor.view.cursor, position);
    keys(&mut workspace, "\"aP");
    assert_eq!(workspace.document.rich_content(), before);
    key(&mut workspace, Input::Escape);
    assert!(
        workspace
            .document
            .snapshot()
            .to_string()
            .contains("\nbeta KeKey\n")
    );
    keys(&mut workspace, "u");
    assert_eq!(workspace.document.rich_content(), before);

    keys(&mut workspace, "KKjx");
    key(&mut workspace, Input::Control('c'));
    assert!(workspace.pi_annotation_overlay().is_none());
    assert_eq!(workspace.document.rich_content(), before);
}
