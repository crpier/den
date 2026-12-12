use super::*;
use crate::{
    document::Document,
    editing::Input,
    workspace::{Effect, PiEvent, PiRequest, PiUpdate, Workspace, completion::CompletionItemView},
};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
    buffer::Buffer,
    style::Color,
};

fn attached_pi(width: u16, height: u16) -> Workspace {
    let mut workspace = Workspace::new(Document::from_text(""));
    workspace.layout_panes(width, height);
    for ch in " pp".chars() {
        if let Some(Effect::Pi(PiRequest::Open { generation, .. })) =
            workspace.handle(Input::Char(ch))
        {
            workspace.finish_pi(PiUpdate {
                generation,
                event: PiEvent::Ready,
            });
        }
    }
    workspace
}

fn assert_badge(buffer: &Buffer, label: &str, color: ThemeColor) {
    let area = buffer.area;
    assert!(
        (area.y..area.bottom()).any(|row| {
            (area.x..area.right()).any(|at| {
                label.chars().enumerate().all(|(offset, ch)| {
                    let x = at + offset as u16;
                    x < area.right()
                        && buffer[(x, row)].symbol().starts_with(ch)
                        && buffer[(x, row)].fg == Color::from(color)
                })
            })
        }),
        "badge {label} should retain its semantic color"
    );
}

#[test]
fn pi_command_menu_keeps_distinct_kinds_in_a_narrow_pane() {
    let theme = Theme::MACCHIATO;
    let items = [
        ("/model", Kind::Pi(PiCommandKind::Action)),
        ("/skill:review", Kind::Pi(PiCommandKind::Skill)),
        ("/fix", Kind::Pi(PiCommandKind::Template)),
        ("/notify", Kind::Pi(PiCommandKind::Extension)),
        ("/usr/", Kind::Folder),
    ];
    let mut terminal = Terminal::new(TestBackend::new(21, 12)).unwrap();
    terminal
        .draw(|frame| {
            let pane = frame.area();
            let caret = Position { x: 2, y: 1 };
            let (menu, _) = paint(
                frame,
                pane,
                pane,
                caret,
                CompletionView {
                    tab_hint: "Tab: accept",
                    prefix: "/".into(),
                    selected: 1,
                    documentation: None,
                    items: items
                        .iter()
                        .map(|&(label, kind)| CompletionItemView {
                            label,
                            suffix: None,
                            detail: Some("Optional long description"),
                            kind,
                            is_import: false,
                        })
                        .collect(),
                },
                &theme,
            )
            .unwrap();
            assert!(!menu.contains(caret));
            assert!(menu.right() <= pane.right());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    for (badge, color) in [
        ("Act", theme.syntax.keyword),
        ("Skill", theme.syntax.enum_member),
        ("Tpl", theme.syntax.r#type),
        ("Ext", theme.syntax.literal),
        ("Dir", theme.syntax.function),
    ] {
        assert_badge(buffer, badge, color);
    }
}

#[test]
fn pi_command_menu_extends_over_the_transcript_only_when_the_draft_is_too_short() {
    let (width, height) = (44, 14);
    let body_height = height - 2; // The buffer row and status are not editor space.
    for (height_key, draft_height) in [('3', 3), ('6', 6)] {
        let mut workspace = attached_pi(width, body_height);
        assert_eq!(workspace.pane_count(), 2);
        for input in [
            Input::Char(height_key),
            Input::Control('w'),
            Input::Char('_'),
            Input::Char('i'),
        ] {
            assert!(workspace.handle(input).is_none());
        }
        let panes = workspace.layout_panes(width, body_height);
        let (_, draft) = panes
            .iter()
            .find(|(id, _)| *id == workspace.active_pane())
            .unwrap();
        assert_eq!(draft.height, draft_height);
        for ch in "/mo".chars() {
            // Do not run any root path requests; the built-in action is enough.
            assert!(matches!(
                workspace.handle(Input::Char(ch)),
                None | Some(Effect::PathCompletion(_))
            ));
        }

        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| super::super::render(frame, &mut workspace))
            .unwrap();
        let caret = terminal.backend_mut().get_cursor_position().unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| -> String { (0..width).map(|x| buffer[(x, y)].symbol()).collect() };
        let menu = (1..height - 1)
            .find(|&y| row(y).contains("Tab: accept"))
            .expect("the shared completion menu must show what Tab will accept");
        assert!(row(menu + 1).contains("/model"));
        assert!(row(caret.y).contains("/mo"));
        assert!(row(height - 1).contains("INSERT"));
        assert!(row(height - 1).ends_with("1:4"));
        if draft_height == 3 {
            assert!(
                menu + 2 < caret.y,
                "the menu must fit above the draft caret"
            );
        } else {
            assert_eq!(menu, caret.y + 1, "keep the menu in the draft when it fits");
        }
        assert!(matches!(
            workspace.handle(Input::Tab),
            Some(Effect::Pi(PiRequest::ListModels))
        ));
    }
}

#[test]
fn pi_command_picker_draws_kind_badges_without_clipping_action_names() {
    let mut workspace = attached_pi(90, 24);
    for ch in " p/".chars() {
        workspace.handle(Input::Char(ch));
    }
    let mut terminal = Terminal::new(TestBackend::new(31, 16)).unwrap();
    let theme = Theme::MACCHIATO;
    terminal
        .draw(|frame| {
            let area = frame.area();
            super::super::picker::paint(frame, area, workspace.picker_mut().unwrap(), &theme);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_badge(buffer, "Action", theme.syntax.keyword);
    for command in [
        "/model",
        "/resume",
        "/thinking",
        "/new",
        "/name",
        "/compact",
    ] {
        assert!(
            (0..buffer.area.height).any(|y| {
                let row: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                row.contains(command)
            }),
            "missing command {command}"
        );
    }
}
