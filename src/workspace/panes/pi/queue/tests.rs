use super::*;
use crate::{
    document::{ImageReference, RichPart, RichSpan},
    workspace::SearchWorker,
};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
    style::Color,
};
use std::{path::PathBuf, sync::Arc};

fn conversation() -> Workspace {
    let mut w = Workspace::new(Document::from_text(""));
    w.layout_panes(80, 24);
    assert!(w.start_pi(PathBuf::from("."), None, true).is_some());
    w.replace_pi_draft(RegisterValue::new(
        "active draft",
        RegisterKind::Characterwise,
    ));
    w
}

fn input(w: &mut Workspace, input: Input) {
    match w.handle(input) {
        None => {}
        Some(Effect::Search(request)) => {
            assert!(
                w.finish_search(SearchWorker::default().run(request))
                    .is_none()
            );
        }
        Some(_) => panic!("a queue key must not deliver work or alter the active draft"),
    }
}

fn keys(w: &mut Workspace, text: &str) {
    for key in text.chars() {
        input(w, Input::Char(key));
    }
}

fn value(text: &str) -> RegisterValue {
    RegisterValue::new(text, RegisterKind::Characterwise)
}

fn enqueue(w: &mut Workspace, value: RegisterValue) -> u64 {
    let row = w.pi.delivery.row(PiQueueKind::FollowUp, value);
    let id = row.id;
    w.pi.delivery.follow_ups.push_back(row);
    id
}

fn select_queue(w: &mut Workspace) {
    keys(w, "  u");
    assert!(w.pi_queue_focused(), "{}", w.message);
}

fn mixed_content() -> RichText {
    let text = "lead\nsource one\nsource two\nscreen.png";
    let annotation = text.find("source one").unwrap()..text.find("\nscreen").unwrap();
    let image = text.find("screen.png").unwrap()..text.len();
    RichText::new(
        text,
        vec![
            RichSpan {
                range: annotation,
                part: RichPart::Annotation {
                    label: "src/lib.rs:3".into(),
                },
            },
            RichSpan {
                range: image,
                part: RichPart::Image(ImageReference {
                    label: "screen.png".into(),
                    bytes: Arc::from([1, 2, 3]),
                    mime_type: "image/png".into(),
                    filename: Some("screen.png".into()),
                    pixel_size: None,
                }),
            },
        ],
    )
    .unwrap()
}

#[test]
fn pi_queue_retracts_whole_rich_item_preserves_the_draft_and_never_undoes_delivery() {
    let mut w = conversation();
    let draft_revision = w.document.revision();
    keys(&mut w, "$h");
    let draft_cursor = w.view.cursor;
    let content = mixed_content();
    enqueue(
        &mut w,
        RegisterValue::from_content(content.clone(), RegisterKind::Characterwise),
    );
    let next = enqueue(&mut w, value("different follow-up"));
    select_queue(&mut w);
    // The rich annotation occupies one displayed line. Yank its neighboring
    // image as an atomic selection, then retract from that continuation line.
    keys(&mut w, "jjvlly");
    let yank = w.registers.get(RegisterName::parse('0')).unwrap();
    assert_eq!(yank.text(), "screen.png");
    assert_eq!(yank.content().spans()[0].part, content.spans()[1].part);
    assert_eq!(w.pi_queue_count(), 2);
    keys(&mut w, "dd");
    let expected = RegisterValue::from_content(content, RegisterKind::Linewise);
    assert_eq!(w.registers.get(None), Some(&expected));
    assert_eq!(w.registers.get(RegisterName::parse('1')), Some(&expected));
    assert_eq!(w.pi_queue_rows().next().unwrap().id, next);
    keys(&mut w, "u");
    input(&mut w, Input::Control('r'));
    assert_eq!(w.pi_queue_count(), 1);
    input(&mut w, Input::Escape);
    assert!(!w.pi_queue_focused());
    assert_eq!(w.document.snapshot().to_string(), "active draft");
    assert_eq!(w.document.revision(), draft_revision);
    assert_eq!(w.view.cursor, draft_cursor);
    keys(&mut w, "p");
    assert_eq!(w.document.rich_spans().len(), 2);
    keys(&mut w, "u");
    assert_eq!(w.document.snapshot().to_string(), "active draft");
    assert_eq!(w.pi_queue_count(), 1);
}

#[test]
fn pi_queue_search_selection_and_horizontal_motion_use_the_generated_target() {
    let mut w = conversation();
    enqueue(&mut w, value("before\ncontinuation"));
    enqueue(&mut w, value("alpha omega tail"));
    select_queue(&mut w);
    input(&mut w, Input::Char('/'));
    input(&mut w, Input::Paste("omega".into()));
    input(&mut w, Input::Enter);
    let buffer = w.pi_queue_buffer().unwrap();
    assert_eq!((buffer.cursor_line(), buffer.cursor_column()), (2, 6));
    keys(&mut w, "llvly");
    assert_eq!(w.registers.get(None).unwrap().text(), "eg");
    assert_eq!(w.pi_queue_count(), 2);
    input(&mut w, Input::Control('c'));
    assert!(!w.pi_queue_focused());
    assert_eq!(w.document.snapshot().to_string(), "active draft");
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn pi_queue_chord_toggles_focus_without_draining_pending_work() {
    let mut w = conversation();
    let id = enqueue(&mut w, value("held message"));
    select_queue(&mut w);
    keys(&mut w, " pu");
    assert!(w.pi_queue_focused());
    keys(&mut w, "  u");
    assert!(!w.pi_queue_focused());
    assert_eq!(w.document.snapshot().to_string(), "active draft");
    assert_eq!(w.pi_queue_rows().next().unwrap().id, id);
    assert_eq!(w.take_usage_delta()["Normal <Space><Space>u"], 2);
}

#[test]
fn pi_queue_never_retargets_dd_after_async_delivery_or_when_hidden() {
    let mut w = conversation();
    let first = enqueue(&mut w, value("first"));
    let second = enqueue(&mut w, value("second"));
    let sentinel = value("do not clobber me");
    w.registers.write(None, sentinel.clone(), true);
    select_queue(&mut w);
    keys(&mut w, "d");
    w.retract_pi_queue_row(first).unwrap();
    w.layout_panes(80, 24);
    keys(&mut w, "d");
    assert_eq!(w.pi_queue_rows().next().unwrap().id, second);
    assert_eq!(w.registers.get(None), Some(&sentinel));
    assert!(w.message.contains("no longer pending"));
    w.layout_panes(80, 24);
    keys(&mut w, "dd");
    assert_eq!(w.pi_queue_rows().next().unwrap().id, second);
    assert_eq!(w.registers.get(None), Some(&sentinel));
    keys(&mut w, "j"); // Deliberately select the surviving row.
    w.layout_panes(3, 5);
    keys(&mut w, "dd");
    assert_eq!(w.pi_queue_rows().next().unwrap().id, second);
    assert_eq!(w.registers.get(None), Some(&sentinel));
    w.layout_panes(80, 24);
    keys(&mut w, "dd");
    assert!(w.pi_queue_rows().next().is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "second\n");
    assert!(w.pi_queue_focused());
    input(&mut w, Input::Escape);
    assert!(!w.pi_queue_focused());
}

#[test]
fn pi_queue_refresh_follows_identity_not_offset_and_rejects_replaced_compaction() {
    let mut w = conversation();
    let first = enqueue(&mut w, value("first"));
    enqueue(&mut w, value("surviving row"));
    w.pi.delivery.compact = Some(
        w.pi.delivery
            .row(PiQueueKind::Compact, value("old instructions")),
    );
    select_queue(&mut w);
    keys(&mut w, "jll");
    w.retract_pi_queue_row(first).unwrap();
    w.layout_panes(80, 24);
    let buffer = w.pi_queue_buffer().unwrap();
    assert_eq!((buffer.cursor_line(), buffer.cursor_column()), (0, 2));
    keys(&mut w, "dd");
    assert_eq!(w.registers.get(None).unwrap().text(), "surviving row\n");
    keys(&mut w, "d");
    w.pi.delivery.compact.as_mut().unwrap().value = value("new instructions");
    w.layout_panes(80, 24);
    keys(&mut w, "d");
    assert_eq!(w.pi_queue_count(), 1);
    assert_eq!(w.registers.get(None).unwrap().text(), "surviving row\n");
    w.layout_panes(80, 24);
    keys(&mut w, "0dd");
    assert_eq!(w.registers.get(None).unwrap().text(), "new instructions\n");
    assert_eq!(w.pi_queue_count(), 0);
}

#[test]
fn pi_queue_ownership_and_empty_compaction_are_not_register_writes() {
    let mut w = conversation();
    w.pi.delivery
        .remote(vec!["first steer".into()], vec!["remote follow-up".into()]);
    let local = enqueue(&mut w, value("follow-up"));
    let recovery =
        w.pi.delivery
            .row(PiQueueKind::Recovery, value("recover me"));
    w.pi.delivery.recover(recovery);
    w.pi.delivery.compact = Some(w.pi.delivery.row(PiQueueKind::Compact, value("")));
    let sentinel = value("prior yank");
    w.registers.write(None, sentinel.clone(), true);
    select_queue(&mut w);
    assert!(w.pi_queue_rows().map(|row| row.kind).eq([
        PiQueueKind::Steer,
        PiQueueKind::RemoteFollowUp,
        PiQueueKind::FollowUp,
        PiQueueKind::Recovery,
        PiQueueKind::Compact,
    ]));
    keys(&mut w, "dd");
    assert_eq!(w.pi_queue_count(), 5);
    assert!(w.message.contains("Pi owns"));
    assert_eq!(w.registers.get(None), Some(&sentinel));
    keys(&mut w, "Gdd");
    assert_eq!(w.pi_queue_count(), 4);
    assert_eq!(w.registers.get(None), Some(&sentinel));
    keys(&mut w, "dd");
    assert_eq!(w.registers.get(None).unwrap().text(), "recover me\n");
    assert_eq!(w.pi_queue_rows().last().unwrap().id, local);
}

fn draw(w: &mut Workspace, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| crate::terminal_ui::render(frame, w))
        .unwrap();
    terminal
}

fn row(terminal: &Terminal<TestBackend>, y: u16) -> String {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

#[test]
fn pi_queue_from_a_draft_stays_in_the_pi_tab_and_can_be_closed_like_a_window() {
    let mut w = conversation();
    w.pi.state = super::super::State::Running;
    input(&mut w, Input::Control('y'));
    assert!(w.document.is_empty());
    assert_eq!(w.pi_queue_count(), 1);
    keys(&mut w, ":tabnew");
    input(&mut w, Input::Enter);
    assert!(!w.is_pi_tab());
    let other_tab = draw(&mut w, 80, 24);
    assert!(!(0..24).any(|y| row(&other_tab, y).contains("Queue 1")));
    select_queue(&mut w);
    assert!(w.is_pi_tab());
    let windows = w.pane_count();
    keys(&mut w, ":close");
    input(&mut w, Input::Enter);
    assert!(!w.pi_queue_focused());
    assert_eq!(w.pane_count(), windows);
    assert!(w.document.is_pi_draft());
    assert_eq!(w.pi_queue_count(), 1);
}

#[test]
fn pi_queue_is_visible_above_the_draft_and_keeps_its_caret_through_resize() {
    let mut w = conversation();
    w.pi.delivery.remote(vec!["steer this".into()], Vec::new());
    enqueue(
        &mut w,
        value("a long follow-up with a horizontal destination"),
    );
    w.pi.delivery.compact = Some(w.pi.delivery.row(PiQueueKind::Compact, value("")));
    let wide = draw(&mut w, 80, 24);
    let header = (0..24)
        .find(|&y| row(&wide, y).contains("Queue 3 · Space Space u"))
        .unwrap();
    assert!(row(&wide, header + 1).contains("Steer · Pi"));
    assert!(row(&wide, header + 2).contains("Follow up"));
    assert!(row(&wide, header + 3).contains("Compact when idle"));
    let theme = crate::theme::Theme::MACCHIATO;
    for (offset, color) in [
        (1, theme.picker_accent),
        (2, theme.git.added),
        (3, theme.syntax.keyword),
    ] {
        assert_eq!(
            wide.backend().buffer()[(0, header + offset)].fg,
            Color::from(color)
        );
    }
    let draft = (0..24)
        .find(|&y| row(&wide, y).contains("active draft"))
        .unwrap();
    assert!(draft > header + 3);

    select_queue(&mut w);
    keys(&mut w, "j$");
    let before = w.pi_queue_buffer().unwrap().view.cursor;
    let mut narrow = draw(&mut w, 18, 12);
    let caret = narrow.backend_mut().get_cursor_position().unwrap();
    assert!(caret.x < 18 && caret.y < 12);
    let panel = w.pi_queue_panel().unwrap();
    assert!(panel.buffer.view.left_column > 0);
    assert_eq!(panel.buffer.view.cursor, before);
    assert!(row(&narrow, caret.y).starts_with("F "));

    let tiny = draw(&mut w, 16, 3);
    assert!((0..3).any(|y| row(&tiny, y).contains("Q3")));
    assert_eq!(w.pi_queue_buffer().unwrap().view.cursor, before);
    let _ = draw(&mut w, 80, 24);
    assert_eq!(w.pi_queue_buffer().unwrap().view.cursor, before);
    input(&mut w, Input::Control('j'));
    assert!(!w.pi_queue_focused());
    assert!(w.document.is_pi_draft());
}
