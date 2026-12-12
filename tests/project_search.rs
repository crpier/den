use den::{
    document::Document,
    editing::{Input, Mode},
    terminal_ui,
    workspace::{Effect, SearchWorker, Workspace},
};
use ratatui::{Terminal, backend::TestBackend, style::Color};
use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};

fn run_picker(w: &mut Workspace, mut effect: Option<Effect>) {
    while let Some(next) = effect {
        let Effect::Picker(request) = next else {
            panic!("expected picker work")
        };
        effect = w.finish_picker(request.run());
    }
}

fn input(w: &mut Workspace, event: Input) {
    let effect = w.handle(event);
    run_picker(w, effect);
}

fn grep(w: &mut Workspace, text: &str) {
    input(w, Input::Char('s'));
    input(w, Input::Char('/'));
    assert_eq!(w.prompt().unwrap().mode, Mode::Insert);
    input(w, Input::Paste(text.into()));
    input(w, Input::Enter);
}

fn git_init(path: &Path) {
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
}

fn visible(terminal: &Terminal<TestBackend>, text: &str) -> bool {
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .any(|row| {
            row.iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
                .contains(text)
        })
}

#[test]
fn project_search_and_quickfix_visits_cannot_save_a_macro_missing_its_navigation() {
    for via_quickfix in [false, true] {
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        let origin = repo.path().join("origin.txt");
        fs::write(&origin, "KEEP\nUNIQUE_TARGET\nTAIL\n").unwrap();
        let mut w = Workspace::open(&origin).unwrap();
        if via_quickfix {
            grep(&mut w, "UNIQUE_TARGET");
            input(&mut w, Input::Control('q'));
            input(&mut w, Input::Char('Q'));
        }
        keys(&mut w, "qaA!");
        input(&mut w, Input::Escape);
        keys(&mut w, "qgg0qa");
        if via_quickfix {
            input(&mut w, Input::Control('q'));
        } else {
            grep(&mut w, "UNIQUE_TARGET");
            assert_eq!(
                w.message,
                "Recording a stopped: project search not supported; previous a kept"
            );
        }
        assert_eq!(w.recording_macro(), None);
        land(&mut w, Input::Enter);
        assert_eq!(w.cursor_line(), 1);
        keys(&mut w, "dd");
        keys(&mut w, "gg0@a");
        assert_eq!(w.document.snapshot().to_string(), "KEEP!!\nTAIL\n");
    }
}

#[test]
fn sw_searches_the_literal_whole_word_under_the_cursor_and_can_filter_results() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "target\n target_suffix\n Target\n").unwrap();
    fs::write(repo.path().join("worker.txt"), "target worker\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    input(&mut w, Input::Escape);
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('w'));
    assert_eq!(w.picker().unwrap().len(), 2);
    input(&mut w, Input::Paste("worker".into()));
    assert_eq!(w.picker().unwrap().len(), 1);
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected open")
    };
    w.finish_open(open.read(None));
    assert_eq!(
        w.document.path(),
        Some(repo.path().join("worker.txt").as_path())
    );
}

#[test]
fn s_question_searches_a_literal_whole_word_and_s_upper_w_searches_live_regex() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "a.b\nA.B\nacb\nprefixacb\na.b_suffix\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();

    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('?'));
    assert_eq!(w.prompt().unwrap().mode, Mode::Insert);
    assert!(w.search_mode_label().is_none());
    input(&mut w, Input::Paste("a.b".into()));
    assert!(w.picker().is_none());
    input(&mut w, Input::Enter);
    assert_eq!(w.picker().unwrap().len(), 1);
    let mut terminal = Terminal::new(TestBackend::new(135, 35)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(visible(&terminal, "a.b"));
    input(&mut w, Input::Control('c'));

    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('W'));
    input(&mut w, Input::Paste("a.b".into()));
    assert_eq!(w.picker().unwrap().len(), 3);
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("A.B".into()));
    assert_eq!(w.picker().unwrap().len(), 1);
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected a live grep result");
    };
    w.finish_open(open.read(None));
    assert_eq!(w.cursor_line(), 1);
}

#[test]
fn quickfix_pins_filtered_results_and_moves_through_the_remaining_entries() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(
        &origin,
        "task keep one\ntask omit\ntask keep two\ntask keep three\n",
    )
    .unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "task");
    input(&mut w, Input::Paste("keep".into()));
    assert_eq!(w.picker().unwrap().len(), 3);
    input(&mut w, Input::Control('q'));
    assert!(w.picker().is_none());
    input(&mut w, Input::Control('k'));
    let open = |w: &mut Workspace, key| {
        let Some(Effect::Open(request)) = w.handle(key) else {
            panic!("expected quickfix open");
        };
        w.finish_open(request.read(None));
    };
    input(&mut w, Input::Char(']'));
    open(&mut w, Input::Char('q'));
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
    assert!(w.persisted_jumps().is_empty()); // Visiting the current location is not a new jump.
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('q'));
    assert_eq!(w.picker().unwrap().title(), "Quickfix");
    assert_eq!(w.picker().unwrap().len(), 3);
    input(&mut w, Input::Down);
    input(&mut w, Input::Escape);
    input(&mut w, Input::Char('d'));
    input(&mut w, Input::Char('d'));
    assert_eq!(w.picker().unwrap().len(), 2);
    input(&mut w, Input::Control('c'));
    input(&mut w, Input::Char(']'));
    open(&mut w, Input::Char('q'));
    assert_eq!(w.cursor_line(), 3);
    input(&mut w, Input::Char(']'));
    input(&mut w, Input::Char('q'));
    assert_eq!(w.cursor_line(), 3);
    input(&mut w, Input::Char('['));
    open(&mut w, Input::Char('q'));
    assert_eq!(w.cursor_line(), 0);
    input(&mut w, Input::Char(']'));
    open(&mut w, Input::Char('Q'));
    assert_eq!(w.cursor_line(), 3);
    input(&mut w, Input::Char('['));
    open(&mut w, Input::Char('Q'));
    assert_eq!(w.cursor_line(), 0);
}

fn keys(w: &mut Workspace, text: &str) {
    for c in text.chars() {
        input(w, Input::Char(c));
    }
}

fn land(w: &mut Workspace, key: Input) {
    let Some(Effect::Open(request)) = w.handle(key) else {
        panic!("expected a file open: {}", w.message)
    };
    w.finish_open(request.read(None));
}

#[test]
fn quickfix_widget_visits_the_last_editor_window_and_stays_out_of_buffers() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("left.txt");
    let right = repo.path().join("right.txt");
    let target = repo.path().join("target.txt");
    fs::write(&origin, "LEFT-WINDOW\n").unwrap();
    fs::write(&right, "RIGHT-WINDOW\n").unwrap();
    fs::write(&target, "heading\nmatch-one\nmatch-two\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    let left_pane = w.active_pane();
    grep(&mut w, "match-");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Char('Q'));
    keys(&mut w, &format!(":vsplit {}", right.display()));
    land(&mut w, Input::Enter);
    let right_pane = w.active_pane();
    input(&mut w, Input::Control('q')); // Open from the right-hand window.
    input(&mut w, Input::Control('k'));
    input(&mut w, Input::Control('h'));
    assert_eq!(w.active_pane(), left_pane);
    input(&mut w, Input::Control('j')); // Revisit the widget from the left.
    input(&mut w, Input::Down);
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "NORMAL  [Quickfix List] [-]"));
    assert!(visible(&terminal, "target.txt|3 col 1|"));
    assert!(!visible(&terminal, "Quickfix  "));
    let theme = den::theme::Theme::MACCHIATO;
    let rows: Vec<_> = terminal
        .backend()
        .buffer()
        .content()
        .chunks(100)
        .filter(|row| {
            row.iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
                .contains("target.txt|")
        })
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][2].fg, Color::from(theme.syntax.function));
    assert_eq!(rows[0][13].fg, Color::from(theme.syntax.r#type));
    assert_eq!(rows[0][2].bg, Color::from(theme.picker_selection));
    assert_eq!(rows[1][2].bg, Color::from(theme.picker_preview_line));
    assert_eq!(rows[1][0].bg, Color::from(theme.background));
    land(&mut w, Input::Enter);
    assert_eq!(w.active_pane(), left_pane);
    assert_eq!(w.document.path(), Some(target.as_path()));
    assert_eq!(w.cursor_line(), 2);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "target.txt|3 col 1|"));
    assert!(visible(&terminal, "RIGHT-WINDOW"));
    assert!(!visible(&terminal, "[Quickfix List]"));
    input(&mut w, Input::Control('l'));
    assert_eq!(w.active_pane(), right_pane);
    assert_eq!(w.document.path(), Some(right.as_path()));
    keys(&mut w, "s ");
    assert_eq!(w.picker().unwrap().len(), 3); // The three files, no widget buffer.
    input(&mut w, Input::Control('c'));
    input(&mut w, Input::Control('j'));
    keys(&mut w, "Q");
    assert!(!w.should_quit);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(!visible(&terminal, "target.txt|3 col 1|"));
    keys(&mut w, "sq");
    assert_eq!(w.picker().unwrap().len(), 2); // Closing a view does not clear it.
}

#[test]
fn quickfix_lists_and_views_follow_tabs_and_a_late_open_does_not_cross_tabs() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("source.txt");
    let target = repo.path().join("result.txt");
    fs::write(&origin, "beta-only\n").unwrap();
    fs::write(&target, "alpha-one\nalpha-two\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "alpha-");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Control('k'));
    keys(&mut w, &format!(":tabnew {}", origin.display()));
    land(&mut w, Input::Enter);
    let second_pane = w.active_pane();
    keys(&mut w, "sq");
    assert!(w.picker().is_none());
    assert!(w.message.contains("empty"));
    input(&mut w, Input::Escape);
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(!visible(&terminal, "Quickfix"));
    grep(&mut w, "beta-only");
    input(&mut w, Input::Control('q'));
    keys(&mut w, "gT");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "alpha-two"));
    input(&mut w, Input::Control('j'));
    let Some(Effect::Open(pending)) = w.handle(Input::Enter) else {
        panic!("expected target open")
    };
    keys(&mut w, "gt");
    w.finish_open(pending.read(None));
    assert_eq!(w.active_pane(), second_pane);
    assert_eq!(w.document.path(), Some(origin.as_path()));
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "[Quickfix List]"));
    assert!(!visible(&terminal, "alpha-two"));
    keys(&mut w, "dd"); // Removing the final entry closes only tab two's widget.
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(!visible(&terminal, "Quickfix"));
    keys(&mut w, "gT");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "[Quickfix List]"));
    assert!(visible(&terminal, "alpha-two"));
}

#[test]
fn quickfix_history_navigates_multiple_investigations_in_both_directions() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("source.txt");
    fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    for term in ["alpha", "beta", "gamma"] {
        grep(&mut w, term);
        input(&mut w, Input::Control('q'));
        input(&mut w, Input::Control('k'));
    }
    for (command, line) in [
        (":qolder", 1),
        (":qolder", 0),
        (":qnewer", 1),
        (":qnewer", 2),
    ] {
        keys(&mut w, command);
        input(&mut w, Input::Enter);
        land(&mut w, Input::Enter);
        assert_eq!(w.cursor_line(), line);
    }
}

#[test]
fn quickfix_swap_restores_each_tabs_visit_and_independent_window_row() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("source.txt");
    fs::write(
        &path,
        "alpha one\nalpha two\nalpha three\nbeta one\nbeta two\n",
    )
    .unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let swap = |w: &mut Workspace| {
        keys(w, ":qswap");
        input(w, Input::Enter);
    };
    grep(&mut w, "alpha");
    input(&mut w, Input::Control('q'));
    keys(&mut w, "j");
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 1);
    input(&mut w, Input::Control('j'));
    keys(&mut w, "k");
    input(&mut w, Input::Control('k'));
    grep(&mut w, "beta");
    input(&mut w, Input::Control('q'));
    keys(&mut w, "j");
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 4);
    keys(&mut w, ":tabnew");
    input(&mut w, Input::Enter);
    swap(&mut w);
    assert!(w.message.contains("No previous Quickfix"));
    keys(&mut w, "gT");
    swap(&mut w);
    input(&mut w, Input::Control('k'));
    keys(&mut w, "sq");
    assert_eq!(w.picker().unwrap().selection(), 1);
    assert_eq!(w.picker().unwrap().len(), 3);
    input(&mut w, Input::Control('c'));
    input(&mut w, Input::Control('j'));
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 0, "window row was separate from the visit");
    input(&mut w, Input::Control('j'));
    swap(&mut w);
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 4);
}

#[test]
fn stale_quickfix_rechecks_unsaved_text_before_relocating_and_updates_the_pin() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("source.txt");
    fs::write(&path, "heading\nxx needle\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    grep(&mut w, "needle");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Control('k'));
    keys(&mut w, "Oextra");
    input(&mut w, Input::Escape);
    keys(&mut w, "]");
    land(&mut w, Input::Char('q'));
    assert!(w.message.contains("relocate to line 3"), "{}", w.message);
    assert_eq!(w.cursor_line(), 0);
    keys(&mut w, "]");
    land(&mut w, Input::Char('q'));
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 3));
    keys(&mut w, "ggsq");
    assert_eq!(w.picker().unwrap().label(0), Some("source.txt:3"));
    land(&mut w, Input::Enter);
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 3));
}

#[test]
fn stale_quickfix_refuses_ambiguous_or_missing_text_without_closing_the_picker() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("target.txt");
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "origin").unwrap();
    fs::write(&path, "needle\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "needle");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Control('k'));
    keys(&mut w, "sq");
    for (contents, reason) in [
        ("other\nneedle\nneedle\n", "multiple nearby matches"),
        ("other\n", "no nearby match"),
    ] {
        fs::write(&path, contents).unwrap();
        land(&mut w, Input::Enter);
        assert!(w.message.contains(reason), "{}", w.message);
        assert_eq!(w.document.path(), Some(origin.as_path()));
        assert!(w.picker().is_some());
        assert!(w.persisted_jumps().is_empty());
    }
}

#[test]
fn pinning_reuses_the_quickfix_window_and_keeps_the_list_if_it_cannot_fit() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    fs::write(&source, "task first\ntask second\n").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    w.layout_panes(100, 24);
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));
    let original = w.layout_panes(100, 24);
    assert_eq!(original.len(), 2);
    input(&mut w, Input::Control('k'));
    grep(&mut w, "second");
    input(&mut w, Input::Control('q'));
    let repinned = w.layout_panes(100, 24);
    assert_eq!(repinned.len(), 2);
    assert_eq!(repinned[1].0, original[1].0);
    keys(&mut w, "Q");
    assert_eq!(w.layout_panes(100, 24).len(), 1);

    grep(&mut w, "first");
    w.layout_panes(100, 3); // No room for the widget; the picker still has results.
    input(&mut w, Input::Control('q'));
    assert!(w.picker().is_none());
    assert_eq!(w.message, "Not enough room for quickfix");
    assert_eq!(w.layout_panes(100, 24).len(), 1);
    input(&mut w, Input::Control('q'));
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 0);
}

#[test]
fn quickfix_keeps_input_on_resize_and_uses_the_command_prompt() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    fs::write(&source, "task first\ntask second\ntask third\n").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Down);
    keys(&mut w, "sq]q"); // Unavailable sequences do not act as bare q.
    w.layout_panes(80, 2);
    w.layout_panes(80, 22);
    keys(&mut w, "dd");
    assert!(!w.document.is_dirty());
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "[Quickfix List]"));
    assert!(visible(&terminal, "source.txt|3 col 1| task third"));
    assert!(!visible(&terminal, "source.txt|2 col 1|"));
    keys(&mut w, ":q");
    input(&mut w, Input::Enter);
    assert!(!w.should_quit);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(!visible(&terminal, "Quickfix"));
    keys(&mut w, ":vsplit");
    input(&mut w, Input::Enter);
    assert_eq!(w.pane_count(), 2);
    let editor = w.active_pane();
    input(&mut w, Input::Control('q'));
    keys(&mut w, ":close");
    input(&mut w, Input::Enter);
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.active_pane(), editor);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(!visible(&terminal, "Quickfix"));
    input(&mut w, Input::Control('q'));
    keys(&mut w, ":qa!");
    input(&mut w, Input::Enter);
    assert!(w.should_quit);
    assert!(!w.document.is_dirty());
}

#[test]
fn removing_a_visited_entry_leaves_a_navigation_gap_not_a_false_marker() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    let result = repo.path().join("result.txt");
    fs::write(&source, "source\n").unwrap();
    fs::write(&result, "task first\ntask second\ntask third\n").unwrap();
    for (removed, direction, expected) in [
        (0, '[', None),
        (0, ']', Some(1)),
        (1, '[', Some(0)),
        (1, ']', Some(2)),
        (2, '[', Some(1)),
        (2, ']', None),
    ] {
        let mut w = Workspace::open(&source).unwrap();
        grep(&mut w, "task");
        input(&mut w, Input::Control('q'));
        for _ in 0..removed {
            input(&mut w, Input::Down);
        }
        land(&mut w, Input::Enter);
        assert_eq!(w.cursor_line(), removed);
        input(&mut w, Input::Control('j'));
        keys(&mut w, "dd");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        assert!(!visible(&terminal, "●"));
        input(&mut w, Input::Control('k'));
        input(&mut w, Input::Char(direction));
        if let Some(line) = expected {
            land(&mut w, Input::Char('q'));
            assert_eq!(w.cursor_line(), line);
        } else {
            input(&mut w, Input::Char('q'));
            assert!(w.message.contains("No further"));
            assert_eq!(w.cursor_line(), removed);
        }
    }
}

#[test]
fn narrow_quickfix_scrolls_real_text_to_show_the_location_and_match() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    let directory = repo
        .path()
        .join("very-long-directory-name/another-long-directory-name");
    fs::create_dir_all(&directory).unwrap();
    fs::write(&source, "source\n").unwrap();
    fs::write(
        directory.join("result.txt"),
        format!(
            "{}task first\n{}task hit\n",
            "x".repeat(160),
            "y".repeat(22)
        ),
    )
    .unwrap();
    let mut w = Workspace::open(&source).unwrap();
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));
    let mut terminal = Terminal::new(TestBackend::new(42, 14)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "very-long-directory-name"));
    keys(&mut w, "j$");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "task hit"));
    keys(&mut w, "0");
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "very-long-directory-name"));
    let mut narrow = Terminal::new(TestBackend::new(30, 12)).unwrap();
    narrow.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    input(&mut w, Input::Char('/'));
    let Some(Effect::Search(request)) = w.handle(Input::Paste("task hit".into())) else {
        panic!("expected narrow Quickfix search");
    };
    w.finish_search(SearchWorker::default().run(request));
    narrow.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&narrow, "task hit"));
}

#[test]
fn quickfix_text_search_selection_and_yank_are_local_and_rows_remain_structured() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    let target = repo.path().join("target.txt");
    fs::write(&source, "editor text\n").unwrap();
    fs::write(&target, "task one\ntask bravo\ntask three\n").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Char('/'));
    let Some(Effect::Search(obsolete)) = w.handle(Input::Paste("three".into())) else {
        panic!("expected first buffer search");
    };
    let mut worker = SearchWorker::default();
    let late = worker.run(obsolete);
    input(&mut w, Input::Control('c'));
    w.finish_search(late);
    input(&mut w, Input::Char('/'));
    let Some(Effect::Search(search)) = w.handle(Input::Paste("bravo".into())) else {
        panic!("expected buffer search");
    };
    w.finish_search(worker.run(search));
    input(&mut w, Input::Enter);
    keys(&mut w, "vey");
    assert_eq!(w.registers.get(None).unwrap().text(), "bravo");
    keys(&mut w, "x");
    assert_eq!(w.message, "Quickfix text is read-only");
    input(&mut w, Input::Char(':'));
    let substitute = "%s/editor/changed/g";
    assert!(w.handle(Input::Paste(substitute.into())).is_none());
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.prompt().unwrap().text, substitute);
    input(&mut w, Input::Control('c'));
    assert_eq!(w.document.path(), Some(source.as_path()));
    assert!(!w.document.is_dirty());
    land(&mut w, Input::Enter);
    assert_eq!(w.document.path(), Some(target.as_path()));
    assert_eq!(w.cursor_line(), 1);
    input(&mut w, Input::Control('j'));
    keys(&mut w, "dd");
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 2);
    assert_eq!(
        fs::read_to_string(target).unwrap(),
        "task one\ntask bravo\ntask three\n"
    );
}

#[test]
fn quickfix_search_reply_stays_with_its_list_under_keymaps() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    let target = repo.path().join("target.txt");
    fs::write(&source, "editor text\n").unwrap();
    fs::write(&target, "task one\ntask bravo\n").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    let origin = w.active_pane();
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));

    input(&mut w, Input::Char('/'));
    let Some(Effect::Search(preview)) = w.handle(Input::Paste("bravo".into())) else {
        panic!("expected a Quickfix search preview");
    };
    input(&mut w, Input::Escape);
    keys(&mut w, "sk");
    input(&mut w, Input::Paste("Ctrl-t".into()));

    w.finish_search(SearchWorker::default().run(preview));
    assert_eq!(w.picker().unwrap().query(), "Ctrl-t");
    assert_eq!(w.cursor_line(), 0);

    input(&mut w, Input::Control('c'));
    assert!(w.picker().is_none());
    assert_eq!(w.prompt().unwrap().text, "bravo");
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "SEARCH · NORMAL  [Quickfix List]"));
    assert!(visible(&terminal, "1/1"));

    input(&mut w, Input::Enter);
    assert!(w.prompt().is_none());
    assert_eq!(w.document.path(), Some(source.as_path()));
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "NORMAL  [Quickfix List]"));
    land(&mut w, Input::Enter);
    assert_eq!(w.active_pane(), origin);
    assert_eq!(w.document.path(), Some(target.as_path()));
    assert_eq!(w.cursor_line(), 1);
}

#[test]
fn quickfix_keeps_register_prefixes_rejected_insert_and_hidden_row_actions_local() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    fs::write(&source, "task one\ntask two\ntask three\n").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    keys(&mut w, "iDIRTY ");
    input(&mut w, Input::Escape);
    let original = w.document.snapshot().to_string();
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));
    keys(&mut w, "\"qdd\"qyy");
    assert!(
        w.registers
            .get(None)
            .unwrap()
            .text()
            .contains("source.txt|1 col 7| DIRTY task one")
    );
    for rejected in ["iaadd", "iQdd", "10001iqdd"] {
        keys(&mut w, rejected);
        assert_eq!(w.document.snapshot().to_string(), original);
        input(&mut w, Input::Escape);
    }
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    keys(&mut w, "i");
    w.message.clear(); // Simulate the transient toast having expired.
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(visible(&terminal, "Insert canceled (Esc)"));
    input(&mut w, Input::Escape);
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert!(!visible(&terminal, "Insert canceled (Esc)"));
    keys(&mut w, "gg2Vy");
    assert_eq!(w.registers.get(None).unwrap().text().lines().count(), 2);
    for _ in 0..2 {
        keys(&mut w, " y");
        let Some(Effect::Clipboard { copy: Some(text) }) = w.handle(Input::Char('y')) else {
            panic!("expected Quickfix clipboard copy");
        };
        assert!(text.contains("source.txt|"));
        w.finish_clipboard(Ok(None));
    }
    keys(&mut w, "ggj");
    w.layout_panes(100, 1);
    keys(&mut w, "dd");
    assert_eq!(w.message, "Resize to see Quickfix rows");
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.message, "Resize to see Quickfix rows");
    w.layout_panes(100, 20);
    input(&mut w, Input::Char('Q'));
    keys(&mut w, "sq");
    assert_eq!(w.picker().unwrap().len(), 3);
    assert_eq!(w.document.snapshot().to_string(), original);
}

#[test]
fn quickfix_delete_keeps_search_and_a_yank_can_be_pasted_back_in_the_editor() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let source = repo.path().join("source.txt");
    let original = "match one\nmatch two\nmatch three\n";
    fs::write(&source, original).unwrap();
    let mut w = Workspace::open(&source).unwrap();
    grep(&mut w, "match");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Char('/'));
    let Some(Effect::Search(search)) = w.handle(Input::Paste("match".into())) else {
        panic!("expected Quickfix search");
    };
    let mut worker = SearchWorker::default();
    w.finish_search(worker.run(search));
    input(&mut w, Input::Enter);
    keys(&mut w, "ndd");
    if let Some(effect) = w.handle(Input::Char('n')) {
        let Effect::Search(search) = effect else {
            panic!("expected Quickfix search work");
        };
        w.finish_search(worker.run(search));
    }
    keys(&mut w, "w\"ayiw");
    land(&mut w, Input::Enter);
    assert_eq!(w.cursor_line(), 2);
    assert_eq!(w.document.snapshot().to_string(), original);

    keys(&mut w, "0\"aP");
    assert_eq!(w.document.line(2), "threematch three");
}

#[test]
fn a_quickfix_split_that_no_longer_fits_does_not_advance_navigation() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    let target = repo.path().join("target.txt");
    fs::write(&origin, "start here\nstay here\n").unwrap();
    fs::write(&target, "task first\ntask second\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    w.layout_panes(80, 20);
    input(&mut w, Input::Char('j'));
    let pane = w.active_pane();
    let document = w.active_document_id();
    let cursor = (w.cursor_line(), w.cursor_column());
    grep(&mut w, "task");
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Char('Q'));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('q'));
    let Some(Effect::Open(open)) = w.handle(Input::Control('v')) else {
        panic!("expected quickfix split request");
    };
    let result = open.read(None);
    assert!(result.is_ok());
    w.layout_panes(2, 1);
    w.finish_open(result);
    assert_eq!(w.message, "Not enough room for another pane");
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.active_pane(), pane);
    assert_eq!(w.active_document_id(), document);
    assert_eq!((w.cursor_line(), w.cursor_column()), cursor);
    assert!(w.persisted_jumps().is_empty());
    assert!(w.picker().is_some());
    input(&mut w, Input::Control('c'));

    w.layout_panes(80, 20);
    input(&mut w, Input::Char(']'));
    let Some(Effect::Open(open)) = w.handle(Input::Char('q')) else {
        panic!("expected first quickfix entry");
    };
    w.finish_open(open.read(None));
    assert_eq!(w.document.path(), Some(target.as_path()));
    assert_eq!(
        w.cursor_line(),
        0,
        "the failed split must not skip a result"
    );
}

#[test]
fn quickfix_pins_marks_in_result_order_even_when_filter_hides_a_mark() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "task first\ntask omit\ntask last\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "task");
    for key in [
        Input::Down,
        Input::Down,
        Input::Tab, // Mark the last row and wrap.
        Input::Tab, // Mark the first row; acceptance uses result order.
    ] {
        input(&mut w, key);
    }
    input(&mut w, Input::Paste("omit".into()));
    assert_eq!(w.picker().unwrap().len(), 1);
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Control('k'));
    for (key, expected) in [(']', 0), (']', 2)] {
        input(&mut w, Input::Char(key));
        let Some(Effect::Open(open)) = w.handle(Input::Char('q')) else {
            panic!("expected open")
        };
        w.finish_open(open.read(None));
        assert_eq!(w.cursor_line(), expected);
    }
}

#[test]
fn sl_reruns_smart_case_regex_and_discards_obsolete_results() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "item red\nITEM RED\nitem blue\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    input(&mut w, Input::Escape);
    input(&mut w, Input::Char('s'));
    assert!(w.handle(Input::Char('l')).is_none());
    assert!(w.picker().unwrap().is_empty());
    let Some(Effect::Picker(old)) = w.handle(Input::Paste("^item.*red$".into())) else {
        panic!("expected live grep")
    };
    assert!(old.not_before().is_some());
    let in_flight = old.run();
    assert!(w.handle(Input::Control('u')).is_none());
    let Some(Effect::Picker(new)) = w.handle(Input::Paste("^ITEM.*RED$".into())) else {
        panic!("expected new query")
    };
    assert!(w.finish_picker(in_flight).is_none());
    assert!(w.picker().unwrap().is_empty());
    run_picker(&mut w, Some(Effect::Picker(new)));
    let picker = w.picker().unwrap();
    assert_eq!(picker.len(), 1);
    assert_eq!(picker.label(0), Some("origin.txt:2"));
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("^item.*red$".into()));
    assert_eq!(w.picker().unwrap().len(), 2);
    input(&mut w, Input::Control('u'));
    assert!(w.picker().unwrap().is_empty());
    assert_eq!(w.picker().unwrap().status(), Some("Type a ripgrep pattern"));
    input(&mut w, Input::Char('['));
    assert!(w.picker().unwrap().status().unwrap().contains("regex"));
    input(&mut w, Input::Control('c'));
    assert!(w.picker().is_none());
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
}

#[test]
fn literal_search_filters_one_snapshot_by_path_or_matching_line_and_previews_in_context() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    fs::create_dir(repo.path().join("src")).unwrap();
    let origin = repo.path().join("src/origin.txt");
    fs::write(&origin, "not searched: axb\n").unwrap();
    fs::write(repo.path().join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(repo.path().join("ignored.txt"), "a.b").unwrap();
    let alpha = repo.path().join("alpha.txt");
    fs::write(&alpha, "context alpha\r\nλ a.b cobalt\r\ncontext after\r\n").unwrap();
    let name = if cfg!(target_os = "linux") {
        OsStr::from_bytes(b"odd\nname\xff.txt")
    } else {
        OsStr::new("odd\nname.txt")
    };
    let odd = repo.path().join(name);
    fs::write(&odd, "context beta\n  a.b alpha.txt").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "a.b");
    assert_eq!(w.picker().unwrap().len(), 2);
    assert_eq!(w.picker().unwrap().label(0), Some("alpha.txt:2"));

    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(visible(&terminal, "context alpha"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .any(|cell| cell.symbol() == "λ" && cell.bg == Color::Rgb(0x30, 0x33, 0x47))
    );
    input(&mut w, Input::Down);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(visible(&terminal, "context beta"));
    assert!(!visible(&terminal, "context alpha"));
    let mut narrow = Terminal::new(TestBackend::new(60, 20)).unwrap();
    narrow
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(visible(&narrow, "context beta"));

    fs::write(repo.path().join("late.txt"), "a.b alpha.txt").unwrap();
    input(&mut w, Input::Paste("alpha.txt".into()));
    assert_eq!(
        w.picker().unwrap().len(),
        2,
        "matches either field, not a fresh search"
    );
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), "alpha.txt");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste(r"^λ a\.b cobalt$".into()));
    assert_eq!(w.picker().unwrap().len(), 1);
    assert_eq!(w.picker().unwrap().label(0), Some("alpha.txt:2"));
    assert!(!w.document.is_dirty());
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected open")
    };
    w.finish_open(open.read(None));
    assert_eq!(
        w.document.path(),
        Some(alpha.canonicalize().unwrap().as_path())
    );
    assert_eq!(w.cursor_line(), 1);
    let hit = "context alpha\r\nλ ".len();
    assert_eq!(w.view.cursor, hit);
    input(&mut w, Input::Control('o'));
    assert_eq!(w.document.path().unwrap(), origin.canonicalize().unwrap());
    assert_eq!(w.view.cursor, 0);
    input(&mut w, Input::Control('i'));
    assert_eq!(w.document.path().unwrap(), alpha.canonicalize().unwrap());
    assert_eq!(w.view.cursor, hit);

    grep(&mut w, "a.b");
    input(&mut w, Input::Paste("odd".into()));
    let Some(Effect::Open(open)) = w.handle(Input::Control('v')) else {
        panic!("expected split open")
    };
    w.finish_open(open.read(None));
    assert_eq!(w.pane_count(), 2);
    assert_eq!(
        w.document.path(),
        Some(odd.canonicalize().unwrap().as_path())
    );
}

#[test]
fn visible_code_results_get_worker_colors_without_losing_the_match_accent() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("example.rs");
    fs::write(&path, "fn main() {\n    let x=\"marker\";\n}\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    grep(&mut w, "marker");
    assert!(
        w.next_picker_rows().is_none(),
        "do not parse undrawn results"
    );
    let mut terminal = Terminal::new(TestBackend::new(160, 25)).unwrap();
    let colors = |terminal: &Terminal<TestBackend>| {
        terminal
            .backend()
            .buffer()
            .content()
            .as_chunks::<160>()
            .0
            .iter()
            .find_map(|row| {
                let text: String = row.iter().map(|cell| cell.symbol()).collect();
                let start = row.windows(6).position(|cells| {
                    cells
                        .iter()
                        .map(|cell| cell.symbol())
                        .eq(["l", "e", "t", " ", "x", "="])
                })?;
                text.contains("example.rs:")
                    .then(|| (row[start].fg, row[start + 6].fg, row[start + 7].fg))
            })
            .expect("visible code result")
    };
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let initial = colors(&terminal);
    let response = w.next_picker_rows().unwrap().run();
    w.finish_picker_preview(response);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let theme = den::theme::Theme::MACCHIATO;
    let (keyword, quote, matched) = colors(&terminal);
    assert_ne!(initial.0, keyword);
    assert_eq!(keyword, theme.syntax.keyword.into());
    assert_eq!(quote, theme.syntax.string.into());
    assert_eq!(matched, theme.picker_accent.into());
    assert!(
        w.next_picker_rows().is_none(),
        "cached rows should not reparse"
    );
}

#[test]
fn grep_preview_keeps_snapshot_context_for_large_or_changed_files_and_shows_far_hits() {
    for large in [false, true] {
        let repo = tempfile::tempdir().unwrap();
        git_init(repo.path());
        let origin = repo.path().join("origin.txt");
        fs::write(&origin, "KEEP ORIGIN").unwrap();
        let nested = repo.path().join("x".repeat(80));
        fs::create_dir(&nested).unwrap();
        fs::create_dir(nested.join("alpha")).unwrap();
        fs::create_dir(nested.join("beta")).unwrap();
        let hit = nested.join("alpha/mod.txt");
        let prefix = "a".repeat(181);
        let body = format!("saved context\n{prefix}needle first\n");
        fs::write(
            nested.join("beta/mod.txt"),
            format!("same line\n{prefix}needle second\n"),
        )
        .unwrap();
        fs::write(
            &hit,
            if large {
                body + &"spare\n".repeat(50_000)
            } else {
                body
            },
        )
        .unwrap();
        let mut w = Workspace::open(&origin).unwrap();
        grep(&mut w, "needle");
        assert_eq!(w.picker().unwrap().len(), 2);
        if !large {
            fs::write(&hit, "new context\nUNRELATED_A\nUNRELATED_B\n").unwrap();
        }
        let preview = w.next_picker_preview().unwrap();
        w.finish_picker_preview(preview.run());
        let mut terminal = Terminal::new(TestBackend::new(77, 30)).unwrap();
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        for text in [
            "alpha/mod.txt:2:182",
            "beta/mod.txt:2:182",
            "saved context",
            "needle first",
            "needle second",
        ] {
            assert!(visible(&terminal, text), "missing {text}");
        }
        assert!(!visible(&terminal, "UNRELATED_A"));
        assert!(!visible(&terminal, "File too large to preview"));
    }
}

#[test]
fn tiny_grep_feedback_reserves_room_for_the_selected_row() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "origin\n").unwrap();
    let target = repo.path().join("target.txt");
    fs::write(
        &target,
        format!("needle one\nneedle two\n{}", "needle row\n".repeat(4095)),
    )
    .unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "needle");
    input(&mut w, Input::Down);
    input(&mut w, Input::Control('q'));
    let mut terminal = Terminal::new(TestBackend::new(58, 4)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(visible(&terminal, "needle two"));
    assert!(visible(&terminal, "4096"));
    assert_eq!(w.picker().unwrap().selection(), 1);
}

#[test]
fn hidden_grep_rows_cannot_be_marked_or_pinned() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let origin = repo.path().join("origin.txt");
    fs::write(&origin, "needle\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    grep(&mut w, "needle");
    let mut terminal = Terminal::new(TestBackend::new(42, 2)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    input(&mut w, Input::Tab);
    assert_eq!(w.message, "Resize to view results");
    input(&mut w, Input::Control('q'));
    assert_eq!(w.message, "Resize to view results");
    assert!(w.picker().is_some());
}

#[test]
fn explicit_project_root_scopes_both_pickers_without_changing_cwd() {
    let repo_a = tempfile::tempdir().unwrap();
    let repo_b = tempfile::tempdir().unwrap();
    git_init(repo_a.path());
    git_init(repo_b.path());
    let a = repo_a.path().join("a.txt");
    fs::write(&a, "marker\n").unwrap();
    let sub = repo_b.path().join("nested folder");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("inside.txt"), "marker\n").unwrap();
    fs::write(repo_b.path().join("outside.txt"), "marker\n").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    let cwd = std::env::current_dir().unwrap();
    let colon = |w: &mut Workspace, command: &str| {
        input(w, Input::Char(':'));
        input(w, Input::Paste(command.into()));
        input(w, Input::Enter);
    };

    colon(&mut w, &format!("project {}", sub.display()));
    input(&mut w, Input::Char('y'));
    input(&mut w, Input::Char('!'));
    assert_eq!(w.message, cwd.display().to_string());
    colon(&mut w, "files");
    assert_eq!(w.picker().unwrap().len(), 1);
    assert_eq!(w.picker().unwrap().label(0), Some("inside.txt"));
    input(&mut w, Input::Control('c'));
    grep(&mut w, "marker");
    assert_eq!(w.picker().unwrap().len(), 1);
    assert_eq!(w.picker().unwrap().label(0), Some("inside.txt:1"));
    input(&mut w, Input::Control('c'));
    colon(&mut w, "project!");
    grep(&mut w, "marker");
    assert_eq!(w.picker().unwrap().label(0), Some("a.txt:1"));
    assert_eq!(w.document.path().unwrap(), a.canonicalize().unwrap());
    assert_eq!(std::env::current_dir().unwrap(), cwd);
}

#[test]
fn editing_resumed_grep_keeps_its_checkout_and_cancel_restores_the_filtered_results() {
    let left = tempfile::tempdir().unwrap();
    let right = tempfile::tempdir().unwrap();
    git_init(left.path());
    git_init(right.path());
    let a = left.path().join("left.txt");
    let b = right.path().join("right.txt");
    fs::write(&a, "seed left\nnew left\n").unwrap();
    fs::write(&b, "seed right\nnew right\n").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    grep(&mut w, "seed");
    input(&mut w, Input::Paste("left".into()));
    input(&mut w, Input::Control('c'));
    keys(&mut w, &format!(":e {}", b.display()));
    land(&mut w, Input::Enter);
    assert_eq!(w.document.path(), Some(b.as_path()));

    keys(&mut w, "sr");
    input(&mut w, Input::Control('o'));
    assert_eq!(w.prompt().unwrap().text, "seed");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("canceled".into()));
    input(&mut w, Input::Control('c'));
    let restored = w.picker().unwrap();
    assert_eq!(restored.query(), "left");
    assert_eq!(restored.label(restored.selection()), Some("left.txt:1"));

    input(&mut w, Input::Control('o'));
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("new".into()));
    input(&mut w, Input::Enter);
    let updated = w.picker().unwrap();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated.label(0), Some("left.txt:2"));
}

#[test]
fn project_search_overlays_modified_files_and_keeps_disk_hits_out_of_the_buffer() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("alpha.txt");
    fs::write(&path, "disk context\r\nold name\r\n").unwrap();
    fs::write(repo.path().join("beta.txt"), "new name\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "ggdGi");
    input(&mut w, Input::Paste("buffer context\nλ new name".into()));
    input(&mut w, Input::Escape);
    grep(&mut w, "name");
    assert_eq!(w.picker().unwrap().len(), 2);
    assert_eq!(w.picker().unwrap().label(0), Some("alpha.txt:2"));
    let preview = w.next_picker_preview().unwrap();
    w.finish_picker_preview(preview.run());
    let mut terminal = Terminal::new(TestBackend::new(120, 25)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    for label in ["Filter", "1 modified", "buffer context", "Ctrl-o edit"] {
        assert!(visible(&terminal, label), "missing {label}");
    }
    input(&mut w, Input::Paste("old".into()));
    assert!(w.picker().unwrap().is_empty());
    input(&mut w, Input::Control('d'));
    assert_eq!(w.picker().unwrap().len(), 1);
    land(&mut w, Input::Control('v'));
    assert!(w.message.contains("Stale"), "{}", w.message);
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.picker().unwrap().query(), "old");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Control('d'));
    land(&mut w, Input::Enter);
    assert!(w.picker().is_none());
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(w.view.cursor, w.document.line_start(1) + "λ new ".len());
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "disk context\r\nold name\r\n"
    );
}

#[test]
fn live_grep_uses_hidden_buffers_respects_ignores_and_toggles_case() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("source.txt");
    let ignored = repo.path().join("ignored.txt");
    fs::write(repo.path().join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(&ignored, "saved\n").unwrap();
    fs::write(&path, "saved\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "iDRAFT ");
    input(&mut w, Input::Escape);
    keys(&mut w, ":e ");
    input(&mut w, Input::Paste(ignored.display().to_string()));
    land(&mut w, Input::Enter);
    keys(&mut w, "iDRAFT ");
    input(&mut w, Input::Escape);
    keys(&mut w, "sl");
    input(&mut w, Input::Paste("^draft.*saved".into()));
    assert_eq!(w.picker().unwrap().len(), 1);
    assert_eq!(w.picker().unwrap().label(0), Some("source.txt:1"));
    input(&mut w, Input::Control('y'));
    assert!(w.picker().unwrap().is_empty());
    input(&mut w, Input::Control('y'));
    assert_eq!(w.picker().unwrap().len(), 1);
    input(&mut w, Input::Control('d'));
    assert!(w.picker().unwrap().is_empty());
}

#[test]
fn editing_the_submitted_query_preserves_word_case_and_disk_options_not_the_filter() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("source.txt");
    fs::write(&path, "DOG\nDOGS\nCATS\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "iDOG ");
    input(&mut w, Input::Escape);
    keys(&mut w, "s?cat");
    input(&mut w, Input::Control('y'));
    input(&mut w, Input::Control('d'));
    input(&mut w, Input::Enter);
    assert!(w.picker().unwrap().is_empty());
    keys(&mut w, "filter");
    input(&mut w, Input::Control('o'));
    assert_eq!(w.prompt().unwrap().text, "cat");
    input(&mut w, Input::Control('u'));
    keys(&mut w, "dog");
    input(&mut w, Input::Enter);
    assert_eq!(w.picker().unwrap().query(), "");
    assert_eq!(w.picker().unwrap().len(), 1);
    land(&mut w, Input::Enter);
    assert!(w.message.contains("Stale"));
}

#[test]
fn stale_marked_disk_result_cannot_open_a_split_or_move_the_caret() {
    let repo = tempfile::tempdir().unwrap();
    git_init(repo.path());
    let path = repo.path().join("source.txt");
    let target = repo.path().join("target.txt");
    fs::write(&path, "origin\n").unwrap();
    fs::write(&target, "needle\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    grep(&mut w, "needle");
    input(&mut w, Input::Tab);
    fs::write(target, "new line\nneedle\n").unwrap();
    land(&mut w, Input::Control('s'));
    assert!(w.message.contains("Stale"));
    assert_eq!(w.pane_count(), 1);
    assert!(w.picker().is_some());
    assert_eq!(w.document.path(), Some(path.as_path()));
}

#[test]
fn git_files_outside_a_checkout_offers_explicit_filesystem_retry_with_the_same_query() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "text\n").unwrap();
    fs::write(dir.path().join(".hidden"), "text").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "sfhidden");
    let picker = w.picker().unwrap();
    assert!(picker.status().unwrap().contains("Ctrl-f"));
    assert!(picker.is_empty());
    input(&mut w, Input::Control('f'));
    let picker = w.picker().unwrap();
    assert_eq!(picker.query(), "hidden");
    assert_eq!(picker.len(), 1);
    assert_eq!(picker.label(0), Some(".hidden"));
}

#[test]
fn project_search_reports_no_worktree_and_no_matches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "text\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    grep(&mut w, "missing");
    assert!(
        w.picker()
            .unwrap()
            .status()
            .unwrap()
            .contains("No Git worktree")
    );
    input(&mut w, Input::Control('c'));
    git_init(dir.path());
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('/'));
    assert_eq!(w.prompt().unwrap().mode, Mode::Insert);
    input(&mut w, Input::Paste("missing".into()));
    input(&mut w, Input::Enter);
    assert!(w.picker().unwrap().is_empty());
    assert_eq!(w.picker().unwrap().status(), None);
    input(&mut w, Input::Control('c'));
    grep(&mut w, "");
    assert!(w.picker().is_none());
    assert_eq!(
        w.document.snapshot().to_string(),
        Document::from_text("text\n").snapshot().to_string()
    );
}
