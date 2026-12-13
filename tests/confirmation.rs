use den::{
    document::{Document, Transaction},
    editing::Input,
    terminal_ui,
    workspace::{
        ConfirmationInput, Effect, PiAnswer, PiEvent, PiQuestion, PiQuestionKind, PiRequest,
        PiUpdate, Workspace,
    },
};
use ratatui::{Terminal, backend::TestBackend};
use std::{fs, path::Path, process::Command};

fn keys(workspace: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for key in sequence.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            key => Input::Char(key),
        };
        if let Some(next) = workspace.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

fn draw(workspace: &mut Workspace, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, workspace))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn send(workspace: &mut Workspace, input: Input, repeat: bool) -> Option<Effect> {
    match workspace.route_confirmation_input(&input, repeat, false) {
        ConfirmationInput::Pass => workspace.handle(input),
        ConfirmationInput::Queued | ConfirmationInput::Ignore => None,
    }
}

fn drained(workspace: &mut Workspace) -> Option<Effect> {
    workspace
        .confirmation_input_drained()
        .or_else(|| workspace.take_confirmed_input())
        .and_then(|input| workspace.handle(input))
}

fn arm(workspace: &mut Workspace) -> String {
    assert!(workspace.request_confirmation_fence());
    assert!(drained(workspace).is_none());
    draw(workspace, 80, 18)
}

#[test]
fn buffer_close_requires_a_current_draw_and_drops_the_accepting_burst() {
    let mut w = Workspace::new(Document::from_text("source"));
    w.use_confirmation_fences();
    keys(&mut w, "i!\x1b:bd\n");
    assert!(w.request_confirmation_fence());
    send(&mut w, Input::Char('d'), false);
    assert!(drained(&mut w).is_none());
    assert!(w.confirming_buffer_close());

    let frame = draw(&mut w, 18, 3);
    assert!(!frame.contains("Discard"));
    send(&mut w, Input::Char('d'), false);
    assert!(!w.request_confirmation_fence());
    assert!(w.confirming_buffer_close());

    draw(&mut w, 80, 18);
    assert!(arm(&mut w).contains("d Discard"));
    send(&mut w, Input::Char('d'), false);
    assert!(w.request_confirmation_fence());
    send(&mut w, Input::Char('d'), true);
    send(&mut w, Input::Char('d'), false);
    send(&mut w, Input::Char('x'), false);
    assert!(drained(&mut w).is_none());
    assert!(!w.confirming_buffer_close());
    assert_eq!(w.document.snapshot().to_string(), "");
    send(&mut w, Input::Char('d'), true);
    assert!(w.modal.pending_keys().is_empty());
}

#[test]
fn a_pending_discard_does_not_authorize_an_edit_after_the_review_was_drawn() {
    let mut w = Workspace::new(Document::from_text("source"));
    w.use_confirmation_fences();
    keys(&mut w, "i!\x1b:bd\n");
    assert!(arm(&mut w).contains("d Discard"));
    send(&mut w, Input::Char('d'), false);
    assert!(w.request_confirmation_fence());

    w.document
        .apply(Transaction::replace(0..0, "new-"), 0, 0)
        .unwrap();
    draw(&mut w, 80, 18);
    assert!(drained(&mut w).is_none());
    assert!(w.confirming_buffer_close());
    assert_eq!(w.document.snapshot().to_string(), "new-!source");
    assert!(arm(&mut w).contains("d Discard"));
}

#[test]
fn close_review_needs_a_new_key_for_each_target_and_cancel_wins_after_resize() {
    let mut w = Workspace::new(Document::from_text("old"));
    w.use_confirmation_fences();
    keys(&mut w, "i-first\x1b:tabnew\ni-second\x1b:qa\n");
    assert!(arm(&mut w).contains("d Discard"));

    // Selecting another row and approving in one burst cannot act on the
    // newly selected buffer. A simultaneous resize also invalidates the draw.
    send(&mut w, Input::Char('j'), false);
    send(&mut w, Input::Char('d'), false);
    assert!(arm(&mut w).contains("d Discard"));
    assert!(!w.should_quit);

    send(&mut w, Input::Char('d'), false);
    assert!(w.request_confirmation_fence());
    drained(&mut w);
    assert!(w.confirming_buffer_close() && !w.should_quit);
    assert!(arm(&mut w).contains("d Discard"));
    send(&mut w, Input::Char('d'), true);
    assert!(!w.request_confirmation_fence());
    send(&mut w, Input::Char('d'), false);
    assert!(w.request_confirmation_fence());
    w.invalidate_confirmation_layout();
    send(&mut w, Input::Escape, false);
    send(&mut w, Input::Escape, false);
    send(&mut w, Input::Char('Q'), false);
    drained(&mut w);
    assert!(!w.confirming_buffer_close() && !w.should_quit);
    keys(&mut w, ":qa\n");
    let review = arm(&mut w);
    assert!(review.contains("-firstold") && review.contains("-second"));
}

fn attached_pi(document: Document) -> (Workspace, u64) {
    let mut w = Workspace::new(document);
    w.layout_panes(80, 18);
    w.use_confirmation_fences();
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = keys(&mut w, "  p") else {
        panic!("expected a Pi open request");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    (w, generation)
}

fn ask_pi(w: &mut Workspace, generation: u64, sequence: u64, kind: PiQuestionKind) {
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Question(PiQuestion {
            sequence,
            title: "Accept the question?".into(),
            kind,
        }),
    });
}

fn confirm_pi(w: &mut Workspace, generation: u64, sequence: u64) {
    ask_pi(
        w,
        generation,
        sequence,
        PiQuestionKind::Confirm {
            message: "Check the details before answering.".into(),
        },
    );
    assert_eq!(w.pi_question_input_sequence(), Some(sequence));
    assert!(w.confirmation_owns_input());
}

fn assert_pi_reply(effect: Option<Effect>, generation: u64, sequence: u64, answer: PiAnswer) {
    let Some(Effect::Pi(PiRequest::Reply(reply))) = effect else {
        panic!("expected a Pi reply");
    };
    assert_eq!((reply.generation, reply.sequence), (generation, sequence));
    assert_eq!(reply.answer, answer);
}

#[test]
fn pi_confirmation_requires_a_fresh_key_and_a_draw_with_both_choices() {
    for (key, confirmed) in [('y', true), ('Y', true), ('n', false), ('N', false)] {
        let (mut w, generation) = attached_pi(Document::from_text("source"));
        let choice = Input::Char(key);
        confirm_pi(&mut w, generation, 1);
        let warming = draw(&mut w, 80, 18);
        assert!(warming.contains("Esc Cancel") && !warming.contains("y Yes"));
        assert!(w.request_confirmation_fence());
        assert!(send(&mut w, choice.clone(), false).is_none());
        assert!(drained(&mut w).is_none());
        assert!(draw(&mut w, 80, 18).contains("y Yes · n No"));

        for (width, height) in [(18, 2), (6, 12)] {
            draw(&mut w, width, height);
            assert!(w.request_confirmation_fence());
            assert!(drained(&mut w).is_none());
            let hidden = draw(&mut w, width, height);
            assert!(!hidden.contains("y/n") && !hidden.contains("y Yes"));
            if height == 2 {
                assert!(hidden.contains("Resize · Esc"));
            }
            assert!(w.handle(choice.clone()).is_none());
            assert!(send(&mut w, choice.clone(), false).is_none());
            assert!(!w.request_confirmation_fence());
        }

        draw(&mut w, 80, 18);
        assert!(arm(&mut w).contains("y Yes · n No"));
        assert!(send(&mut w, choice.clone(), true).is_none());
        assert!(matches!(
            w.route_confirmation_input(&choice, false, true),
            ConfirmationInput::Ignore
        ));
        assert!(!w.request_confirmation_fence());
        assert!(send(&mut w, choice.clone(), false).is_none());
        assert!(w.request_confirmation_fence());
        assert!(send(&mut w, choice.clone(), false).is_none());
        assert_pi_reply(
            drained(&mut w),
            generation,
            1,
            PiAnswer::Confirmed(confirmed),
        );
        assert!(drained(&mut w).is_none());
        assert!(matches!(
            w.route_confirmation_input(&choice, true, false),
            ConfirmationInput::Ignore
        ));
    }
}

#[test]
fn pi_confirmation_drops_queued_answers_after_resize_replacement_or_timeout() {
    let (mut w, generation) = attached_pi(Document::from_text("source"));
    confirm_pi(&mut w, generation, 1);
    assert!(arm(&mut w).contains("y Yes · n No"));
    send(&mut w, Input::Char('y'), false);
    assert!(w.request_confirmation_fence());
    w.invalidate_confirmation_layout();
    assert!(draw(&mut w, 18, 2).contains("Resize · Esc"));
    assert!(drained(&mut w).is_none());

    draw(&mut w, 80, 18);
    assert!(arm(&mut w).contains("y Yes · n No"));
    send(&mut w, Input::Char('y'), false);
    assert!(w.request_confirmation_fence());
    confirm_pi(&mut w, generation, 2);
    assert!(drained(&mut w).is_none());

    assert!(arm(&mut w).contains("y Yes · n No"));
    send(&mut w, Input::Char('n'), false);
    assert!(w.request_confirmation_fence());
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::QuestionClosed {
            sequence: 2,
            timed_out: true,
        },
    });
    assert!(drained(&mut w).is_none());
    assert_eq!(w.pi_question_input_sequence(), None);
}

#[test]
fn pi_confirmation_cancel_wins_while_hidden_and_fenced() {
    for cancel in [Input::Escape, Input::Control('c')] {
        let (mut w, generation) = attached_pi(Document::from_text("source"));
        confirm_pi(&mut w, generation, 3);
        assert!(arm(&mut w).contains("y Yes · n No"));
        send(&mut w, Input::Char('y'), false);
        assert!(w.request_confirmation_fence());
        let hidden = draw(&mut w, 18, 2);
        assert!(hidden.contains("Resize · Esc"));
        assert!(matches!(
            w.route_confirmation_input(&cancel, false, true),
            ConfirmationInput::Queued
        ));
        assert_pi_reply(drained(&mut w), generation, 3, PiAnswer::Cancelled);
        assert_eq!(w.pi_question_input_sequence(), None);
        assert!(drained(&mut w).is_none());
    }
}

#[test]
fn only_pi_confirmations_use_the_decision_fence() {
    let (mut w, generation) = attached_pi(Document::from_text("source"));
    ask_pi(
        &mut w,
        generation,
        1,
        PiQuestionKind::Input {
            placeholder: "Type a name".into(),
        },
    );
    assert!(!w.confirmation_owns_input());
    assert!(!w.request_confirmation_fence());
    send(&mut w, Input::Char('y'), false);
    send(&mut w, Input::Char('n'), false);
    assert_pi_reply(
        send(&mut w, Input::Enter, false),
        generation,
        1,
        PiAnswer::Text("yn".into()),
    );
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::QuestionClosed {
            sequence: 1,
            timed_out: false,
        },
    });
    ask_pi(
        &mut w,
        generation,
        2,
        PiQuestionKind::Select(vec!["One".into()]),
    );
    assert!(!w.confirmation_owns_input() && !w.request_confirmation_fence());
    assert!(w.picker().is_some());
}

fn oversized_pi_quote(document: Document) -> Workspace {
    let (mut w, _) = attached_pi(document);
    assert!(keys(&mut w, "gtggV  a").is_none());
    assert!(w.confirmation_owns_input());
    w
}

#[test]
fn annotation_choices_require_a_fresh_visible_press_and_cancel_wins() {
    let source = "selected text ".repeat(700);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("doc.md");
    fs::write(&path, &source).unwrap();
    for (key, label) in [
        ('e', "e Excerpt from start"),
        ('r', "r File and lines only"),
    ] {
        let mut w = oversized_pi_quote(Document::open(&path).unwrap());
        let choice = Input::Char(key);
        assert!(w.request_confirmation_fence());
        assert!(send(&mut w, choice.clone(), false).is_none());
        assert!(drained(&mut w).is_none());
        assert!(!draw(&mut w, 20, 4).contains(label));
        assert!(send(&mut w, choice.clone(), false).is_none());
        assert!(!w.request_confirmation_fence());

        draw(&mut w, 80, 18);
        assert!(arm(&mut w).contains(label));
        assert!(send(&mut w, choice.clone(), true).is_none());
        assert!(w.confirmation_owns_input());
        assert!(!w.request_confirmation_fence());

        let selection = w.view.selection;
        let cursor = w.view.cursor;
        assert!(send(&mut w, choice.clone(), false).is_none());
        assert!(w.request_confirmation_fence());
        assert!(send(&mut w, Input::Escape, false).is_none());
        assert!(drained(&mut w).is_none());
        assert!(!w.confirmation_owns_input());
        assert!(matches!(
            w.route_confirmation_input(&choice, true, false),
            ConfirmationInput::Ignore
        ));
        assert_eq!(w.view.selection, selection);
        assert_eq!(w.view.cursor, cursor);

        assert!(keys(&mut w, "  a").is_none());
        assert!(arm(&mut w).contains(label));
        assert!(send(&mut w, choice, false).is_none());
        assert!(w.request_confirmation_fence());
        assert!(send(&mut w, Input::Control('y'), false).is_none());
        assert!(drained(&mut w).is_none());
        assert!(!w.confirmation_owns_input());
        assert_eq!(w.message, "Annotation added to the Pi draft; nothing sent");
        assert_eq!(w.document.snapshot().to_string(), source);
        assert!(keys(&mut w, "  p").is_none());
        let draft = w.document.snapshot().to_string();
        if key == 'e' {
            assert!(draft.starts_with(&format!(
                "Annotation from {}:1 (excerpt):\n",
                path.display()
            )));
            assert_eq!(draft.matches("Annotation from").count(), 1);
        } else {
            assert_eq!(draft, format!("File: {}:1-1\n", path.display()));
        }
    }
}

#[test]
fn annotation_option_not_offered_does_not_queue_an_approval() {
    let mut w = oversized_pi_quote(Document::from_text(&"selected text ".repeat(700)));
    let frame = arm(&mut w);
    assert!(frame.contains("e Excerpt from start"));
    assert!(!frame.contains("r File and lines only"));
    assert!(send(&mut w, Input::Char('r'), false).is_none());
    assert!(!w.request_confirmation_fence());
    assert!(w.confirmation_owns_input());
}

fn init_git(root: &Path) {
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(root)
            .status()
            .unwrap()
            .success()
    );
}

async fn open_stage_review(w: &mut Workspace) {
    let Some(Effect::GitStage(stage)) = keys(w, "gA") else {
        panic!("expected a Git staging request: {}", w.message);
    };
    w.finish_git_stage(stage.run().await);
    assert!(w.reviewing_git_stage());
}

#[tokio::test]
async fn staged_approval_cannot_cross_review_replacement_or_resize() {
    let root = tempfile::tempdir().unwrap();
    init_git(root.path());
    let path = root.path().join("source.txt");
    fs::write(&path, "saved\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.use_confirmation_fences();
    keys(&mut w, "iunsaved-\x1b");
    open_stage_review(&mut w).await;
    assert!(arm(&mut w).contains("s Stage saved"));
    send(&mut w, Input::Char('s'), false);
    assert!(w.request_confirmation_fence());

    // The test replaces the review before the reader delivers its old marker.
    // Even an identical review of the same paths is a new decision.
    w.handle(Input::Escape);
    open_stage_review(&mut w).await;
    assert!(drained(&mut w).is_none());
    assert!(w.reviewing_git_stage());
    assert!(arm(&mut w).contains("s Stage saved"));
    send(&mut w, Input::Char('s'), false);
    assert!(w.request_confirmation_fence());
    w.invalidate_confirmation_layout();
    assert!(!draw(&mut w, 19, 3).contains("s Stage saved"));
    assert!(drained(&mut w).is_none());
    assert!(!root.path().join(".git/index").exists());

    draw(&mut w, 80, 18);
    assert!(arm(&mut w).contains("s Stage saved"));
    send(&mut w, Input::Char('s'), false);
    send(&mut w, Input::Char('q'), false);
    assert!(w.request_confirmation_fence());
    assert!(drained(&mut w).is_none());
    assert!(!w.reviewing_git_stage());
    assert_eq!(w.message, "Staging canceled");
    assert!(!root.path().join(".git/index").exists());

    open_stage_review(&mut w).await;
    assert!(arm(&mut w).contains("s Stage saved"));
    send(&mut w, Input::Char('s'), false);
    assert!(w.request_confirmation_fence());
    let Some(Effect::GitStage(stage)) = drained(&mut w) else {
        panic!("expected Git stage after fresh approval");
    };
    w.finish_git_stage(stage.run().await);
    assert!(root.path().join(".git/index").is_file());
    assert_eq!(fs::read_to_string(path).unwrap(), "saved\n");
    assert!(w.document.is_dirty());
}

#[tokio::test]
async fn explorer_applies_only_after_visible_enter_and_not_repeat() {
    let root = tempfile::tempdir().unwrap();
    init_git(root.path());
    let path = root.path().join("source.txt");
    let created = root.path().join("created.txt");
    fs::write(&path, "saved\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.use_confirmation_fences();
    let Some(Effect::Explorer(open)) = keys(&mut w, " E") else {
        panic!("expected Explorer");
    };
    w.finish_explorer(open.run().await);
    keys(&mut w, "ocreated.txt\x1b:w\n");
    assert!(w.request_confirmation_fence());
    send(&mut w, Input::Enter, false);
    assert!(drained(&mut w).is_none());
    assert!(w.reviewing_explorer() && !created.exists());
    assert!(draw(&mut w, 20, 4).contains("Resize"));
    send(&mut w, Input::Enter, false);
    assert!(!w.request_confirmation_fence());
    assert!(w.reviewing_explorer() && !created.exists());

    draw(&mut w, 80, 18);
    assert!(arm(&mut w).contains("Enter Apply"));
    send(&mut w, Input::Enter, true);
    assert!(!w.request_confirmation_fence());
    send(&mut w, Input::Enter, false);
    assert!(w.request_confirmation_fence());
    send(&mut w, Input::Enter, false);
    send(&mut w, Input::Escape, false);
    assert!(drained(&mut w).is_none());
    assert!(!w.reviewing_explorer() && !created.exists());

    keys(&mut w, ":w\n");
    assert!(arm(&mut w).contains("Enter Apply"));
    send(&mut w, Input::Enter, false);
    assert!(w.request_confirmation_fence());
    let Some(Effect::Explorer(apply)) = drained(&mut w) else {
        panic!("expected Explorer apply");
    };
    w.finish_explorer(apply.run().await);
    assert!(created.is_file());
}

#[test]
fn exploration_reset_cancellation_preserves_progress_and_delete_needs_fresh_enter() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("scope.txt");
    fs::write(&path, "zero\none").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.use_confirmation_fences();
    keys(&mut w, ":coverage\n xvsu");
    draw(&mut w, 80, 18);
    send(&mut w, Input::Control('r'), false);
    send(&mut w, Input::Enter, false);
    assert!(arm(&mut w).contains("Esc Cancel · Enter Reset"));
    send(&mut w, Input::Enter, false);
    assert!(w.request_confirmation_fence());
    send(&mut w, Input::Escape, false);
    assert!(drained(&mut w).is_none());
    assert!(draw(&mut w, 80, 18).contains("Active · 100%"));
    send(&mut w, Input::Control('d'), false);
    assert!(arm(&mut w).contains("Esc Cancel · Enter Delete"));
    send(&mut w, Input::Enter, true);
    assert!(!w.request_confirmation_fence());
    send(&mut w, Input::Enter, false);
    assert!(w.request_confirmation_fence());
    assert!(drained(&mut w).is_none());
    assert!(!draw(&mut w, 80, 18).contains("File · scope.txt"));
    // The replacement picker also accepts Enter, but not a held repeat from
    // the Delete decision (it would otherwise start a new exploration).
    send(&mut w, Input::Enter, true);
    assert!(w.coverage_menu_open());
}
