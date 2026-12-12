use den::{
    document::Document,
    editing::Input,
    terminal_ui,
    workspace::{Effect, PickerRequest, Workspace},
};
use ratatui::{
    Terminal,
    backend::TestBackend,
    style::{Color, Modifier},
};
use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt, path::Path, process::Command, time::Instant};

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    for c in text.chars() {
        assert!(w.handle(Input::Char(c)).is_none());
    }
    w.handle(Input::Enter)
}

fn request(effect: Option<Effect>) -> PickerRequest {
    let Some(Effect::Picker(request)) = effect else {
        panic!("expected picker work")
    };
    request
}

fn complete(w: &mut Workspace, effect: Option<Effect>) {
    let mut next = effect;
    while next.is_some() {
        next = w.finish_picker(request(next).run());
    }
}

fn input(w: &mut Workspace, input: Input) {
    let effect = w.handle(input);
    complete(w, effect);
}

fn labels(w: &Workspace) -> Vec<&str> {
    let picker = w.picker().unwrap();
    (0..picker.len())
        .map(|i| picker.label(i).unwrap())
        .collect()
}

fn keymap_rows(w: &Workspace) -> impl Iterator<Item = (&str, &str, &str, &str)> {
    let picker = w.picker().unwrap();
    (0..picker.len())
        .filter_map(|index| picker.keymap(index))
        .map(|row| (row.context.label(), row.mode, row.mapping, row.alias))
}

fn open_keymaps(w: &mut Workspace) {
    input(w, Input::Char('s'));
    input(w, Input::Char('k'));
    assert_eq!(w.picker().unwrap().title(), "Keybindings");
}

#[test]
fn pending_acceptance_follows_discovery_and_filter_once_with_the_requested_split() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let origin = dir.path().join("a.txt");
    let target = dir.path().join("target.txt");
    fs::write(&origin, "origin").unwrap();
    fs::write(&target, "destination").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    w.layout_panes(100, 30);
    let discovery = request(keys(&mut w, ":files"));
    assert!(w.handle(Input::Paste("target".into())).is_none());
    input(&mut w, Input::Control('v'));
    input(&mut w, Input::Enter);
    assert!(
        w.picker()
            .unwrap()
            .status()
            .unwrap()
            .contains("Opening when ready")
    );
    let filter = request(w.finish_picker(discovery.run()));
    let Some(Effect::Open(open)) = w.finish_picker(filter.run()) else {
        panic!("queued split should open after filtering");
    };
    assert!(w.picker_opening());
    for key in "ddQ".chars() {
        assert!(w.handle(Input::Char(key)).is_none());
    }
    w.finish_open(open.read(None));
    assert_eq!(w.document.path(), Some(target.as_path()));
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.document.snapshot().to_string(), "destination");
    assert!(!w.should_quit);
}

#[test]
fn query_edits_escape_empty_results_and_terminal_handoff_invalidate_pending_acceptance() {
    let mut w = Workspace::new(Document::from_text("origin"));
    let initial = request(keys(&mut w, ":buffers"));
    input(&mut w, Input::Enter);
    let revised = request(w.handle(Input::Paste("Name".into())));
    assert!(w.finish_picker(initial.run()).is_none());
    assert!(w.finish_picker(revised.run()).is_none());
    assert_eq!(w.picker().unwrap().len(), 1);
    let empty = request(w.handle(Input::Paste("no-match".into())));
    input(&mut w, Input::Enter);
    assert!(w.finish_picker(empty.run()).is_none());
    assert!(!w.picker_acceptance_ready());
    let restored = request(w.handle(Input::Control('u')));
    input(&mut w, Input::Enter);
    input(&mut w, Input::Escape);
    assert!(w.finish_picker(restored.run()).is_none());
    assert_eq!(w.picker().unwrap().len(), 1);
    let filter = request(w.handle(Input::Paste("Name".into())));
    input(&mut w, Input::Enter);
    assert!(w.apply_picker_response(filter.run()).is_none());
    assert!(w.picker_acceptance_ready());
    // Buffered typing arrives before the terminal's input fence.
    input(&mut w, Input::Char('x'));
    assert!(w.take_picker_acceptance().is_none());
    assert_eq!(w.picker().unwrap().query(), "Namex");
    assert_eq!(w.document.snapshot().to_string(), "origin");
}

#[test]
fn resume_reranks_by_identity_reviews_hidden_marks_and_skips_missing_targets() {
    let dir = tempfile::tempdir().unwrap();
    for file in ["origin", "mark-a.txt", "mark-b.txt", "mark-c.txt"] {
        fs::write(dir.path().join(file), file).unwrap();
    }
    let mut w = Workspace::open(&dir.path().join("origin")).unwrap();
    mark_file_pair(&mut w);
    input(&mut w, Input::Down);
    input(&mut w, Input::Control('c'));
    fs::write(dir.path().join("mark-0.txt"), "new").unwrap();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('r'));
    let picker = w.picker().unwrap();
    assert_eq!(picker.query(), "mark-");
    assert_eq!(picker.label(picker.selection()), Some("mark-b.txt"));
    input(&mut w, Input::Char('c'));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("2 marked · 1 hidden"), "{screen}");
    assert!(screen.contains("Enter: 2 files · Ctrl-q: 2 locations"));
    input(&mut w, Input::Control('g'));
    assert_eq!(labels(&w), ["mark-a.txt", "mark-c.txt"]);
    input(&mut w, Input::Control('g'));
    assert_eq!(labels(&w), ["mark-c.txt"]);
    input(&mut w, Input::Control('c'));
    fs::remove_file(dir.path().join("mark-c.txt")).unwrap();
    input(&mut w, Input::Char('s'));
    let refresh = w.handle(Input::Char('r'));
    input(&mut w, Input::Enter);
    complete(&mut w, refresh);
    assert!(w.picker().unwrap().status().unwrap().contains("changed"));
    input(&mut w, Input::Control('g'));
    assert_eq!(labels(&w), ["mark-a.txt"]);
    input(&mut w, Input::Control('z'));
    assert!(labels(&w).is_empty());
    assert!(w.handle(Input::Enter).is_none());
    assert!(!w.picker_opening());
}

#[test]
fn compact_picker_shows_mark_outcomes_and_review_exit_with_one_result_row() {
    let dir = tempfile::tempdir().unwrap();
    for file in ["origin", "mark-a.txt", "mark-b.txt", "mark-c.txt"] {
        fs::write(dir.path().join(file), file).unwrap();
    }
    let mut w = Workspace::open(&dir.path().join("origin")).unwrap();
    mark_file_pair(&mut w);
    input(&mut w, Input::Paste("missing".into()));
    let mut terminal = Terminal::new(TestBackend::new(38, 8)).unwrap();
    let mut draw = |w: &mut Workspace| {
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    };
    let filtered = draw(&mut w);
    assert!(filtered.contains("2 marked · 2 hidden"), "{filtered}");
    assert!(
        filtered.contains("Enter: 2 files · Ctrl-q: 2 pins"),
        "{filtered}"
    );

    input(&mut w, Input::Control('g'));
    let review = draw(&mut w);
    assert!(review.contains("Ctrl-g back · Tab unmark"), "{review}");
    assert!(review.contains("mark-a.txt"), "{review}");
    input(&mut w, Input::Control('g'));
    assert!(labels(&w).is_empty());
}

#[test]
fn resume_refetches_grep_and_does_not_transfer_marks_to_changed_lines() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let file = dir.path().join("hits.txt");
    fs::write(&file, "one hit\ntwo hits\n").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('/'));
    input(&mut w, Input::Paste("hit".into()));
    input(&mut w, Input::Enter);
    input(&mut w, Input::Tab);
    input(&mut w, Input::Control('t'));
    input(&mut w, Input::Paste("two".into()));
    input(&mut w, Input::Control('c'));
    fs::write(&file, "new hit\ntwo hits\ntwo more hits\n").unwrap();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('r'));
    assert_eq!(w.picker().unwrap().query(), "two");
    assert_eq!(w.picker().unwrap().filter_mode(), "Regex");
    assert_eq!(labels(&w), ["hits.txt:2", "hits.txt:3"]);
    assert!(w.picker().unwrap().status().unwrap().contains("changed"));
    input(&mut w, Input::Control('g'));
    assert_eq!(labels(&w), ["hits.txt:2", "hits.txt:3"]);
}

#[test]
fn live_grep_marks_protect_hits_until_review_pin_or_clear() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let file = dir.path().join("hits.txt");
    fs::write(&file, "one hit\ntwo hits\n").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('l'));
    input(&mut w, Input::Paste("hit".into()));
    input(&mut w, Input::Tab);
    input(&mut w, Input::Tab);
    input(&mut w, Input::Char('s'));
    assert_eq!(w.picker().unwrap().query(), "hit");
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(
        screen.contains("Enter: 1 file · Ctrl-q: 2 locations"),
        "{screen}"
    );
    input(&mut w, Input::Control('g'));
    input(&mut w, Input::Tab);
    assert_eq!(labels(&w), ["hits.txt:2"]);
    input(&mut w, Input::Control('z'));
    input(&mut w, Input::Char('s'));
    assert_eq!(labels(&w), ["hits.txt:2"]);
}

#[test]
fn picker_refuses_blind_acceptance_after_shrinking_and_keeps_keymap_details_readable() {
    let mut w = Workspace::new(Document::from_text("origin"));
    open_keymaps(&mut w);
    input(&mut w, Input::Paste("write".into()));
    let mut terminal = Terminal::new(TestBackend::new(77, 30)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let rows = (0..30).map(|y| (0..77).map(|x| buffer[(x, y)].symbol()).collect::<String>());
    assert!(
        rows.into_iter()
            .any(|row| row.contains("uppercase appends on write"))
    );
    terminal.backend_mut().resize(23, 20);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let details = (0..20)
        .map(|y| {
            (0..23)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(details.contains("appends on write"), "{details}");
    input(&mut w, Input::Control('c'));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char(' '));
    assert!(!w.picker().unwrap().is_empty());
    terminal.backend_mut().resize(23, 2);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    input(&mut w, Input::Enter);
    assert!(w.picker().is_some());
    assert_eq!(w.message, "Resize to view results");
}

fn frame(terminal: &mut Terminal<TestBackend>, w: &mut Workspace) -> String {
    terminal
        .draw(|frame| terminal_ui::render(frame, w))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn picker_keys(w: &mut Workspace, sequence: &str) {
    for key in sequence.chars() {
        input(w, Input::Char(key));
    }
}

fn picker_project(root: &Path) -> Workspace {
    git(root, &["init", "-q"]);
    fs::write(root.join("origin.txt"), "first line\nsecond line\n").unwrap();
    fs::write(root.join("target.txt"), "target contents\n").unwrap();
    git(root, &["add", "--", "origin.txt", "target.txt"]);
    Workspace::open(&root.join("origin.txt")).unwrap()
}

async fn start_project_exploration(w: &mut Workspace) {
    picker_keys(w, " xx");
    input(w, Input::Paste("New · Project".into()));
    input(w, Input::Enter);
    let scan = w.next_coverage_scan(Instant::now()).0.unwrap();
    w.finish_coverage_scan(scan.run().await, Instant::now());
}

#[tokio::test]
async fn file_and_exploration_pickers_only_accept_visible_results() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = picker_project(dir.path());
    start_project_exploration(&mut w).await;
    let mut terminal = Terminal::new(TestBackend::new(100, 25)).unwrap();
    let origin = w.active_document_id();
    for (picker, title) in [
        ("sf", "Git files"),
        (" xe", "Exclude from exploration"),
        (" xf", "Exploration files"),
    ] {
        picker_keys(&mut w, picker);
        let wide = frame(&mut terminal, &mut w);
        assert!(wide.contains("target.txt"), "{picker:?}: {wide}");

        terminal.backend_mut().resize(40, 2);
        frame(&mut terminal, &mut w);
        input(&mut w, Input::Paste("target".into()));
        let narrow = frame(&mut terminal, &mut w);
        assert!(
            narrow.contains("target") && !narrow.contains("target.txt"),
            "{picker:?}: {narrow}"
        );
        assert!(!w.picker_accepts_synchronously(&Input::Enter));
        assert!(w.handle(Input::Enter).is_none(), "{picker:?}");

        terminal.backend_mut().resize(100, 25);
        let restored = frame(&mut terminal, &mut w);
        assert!(
            restored.to_lowercase().contains(&title.to_lowercase())
                && restored.contains("target.txt"),
            "{picker:?}: {restored}"
        );
        assert_eq!(w.active_document_id(), origin);
        input(&mut w, Input::Control('c'));
    }
}

#[tokio::test]
async fn exploration_acceptance_requests_an_input_fence() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = picker_project(dir.path());
    start_project_exploration(&mut w).await;
    let mut terminal = Terminal::new(TestBackend::new(100, 25)).unwrap();

    // A visit can fence Enter before dispatch or guard the open until the
    // frontend can drain the burst on completion.
    picker_keys(&mut w, " xf");
    input(&mut w, Input::Paste("target".into()));
    frame(&mut terminal, &mut w);
    let fenced = w.picker_accepts_synchronously(&Input::Enter);
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected a visit to the visible target");
    };
    if !fenced {
        assert!(w.picker_opening() || w.command_opening());
        picker_keys(&mut w, "dd");
        assert_eq!(
            w.document.snapshot().to_string(),
            "first line\nsecond line\n"
        );
    }
    w.finish_open(open.read(None));
    assert_eq!(
        w.document.path(),
        Some(dir.path().join("target.txt").as_path())
    );

    for picker in [" xf", " xe"] {
        picker_keys(&mut w, picker);
        input(&mut w, Input::Paste("target".into()));
        frame(&mut terminal, &mut w);
        assert!(
            w.picker_accepts_synchronously(&Input::Enter),
            "{picker:?} must fence trailing input before returning to the editor"
        );
        input(&mut w, Input::Enter);
    }
    picker_keys(&mut w, " xf");
    input(&mut w, Input::Paste("target".into()));
    let remaining = frame(&mut terminal, &mut w);
    assert!(remaining.contains("No matches"), "{remaining}");
    assert_eq!(
        fs::read_to_string(dir.path().join("target.txt")).unwrap(),
        "target contents\n"
    );
}

#[test]
fn normal_q_closes_explorations_but_insert_q_edits_its_filter() {
    let mut w = Workspace::new(Document::from_text("first line\nsecond line\n"));
    let mut terminal = Terminal::new(TestBackend::new(100, 25)).unwrap();
    picker_keys(&mut w, "j xxzzQQ");
    let typing = frame(&mut terminal, &mut w);
    assert!(
        typing.contains("Explorations") && typing.contains("zzQQ"),
        "{typing}"
    );
    input(&mut w, Input::Escape);
    input(&mut w, Input::Char('Q'));
    assert!(!frame(&mut terminal, &mut w).contains("Explorations"));
    assert!(!w.should_quit);
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(
        w.document.snapshot().to_string(),
        "first line\nsecond line\n"
    );
}

#[test]
fn exploration_keymaps_return_to_the_normal_list_without_replacing_picker_resume() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = picker_project(dir.path());
    let mut terminal = Terminal::new(TestBackend::new(100, 25)).unwrap();
    picker_keys(&mut w, "sf");
    input(&mut w, Input::Paste("target".into()));
    input(&mut w, Input::Control('c'));
    picker_keys(&mut w, "j xx");
    input(&mut w, Input::Paste("current file".into()));
    input(&mut w, Input::Escape);
    picker_keys(&mut w, "sk");
    let help = frame(&mut terminal, &mut w);
    assert!(
        help.contains("Keymaps:"),
        "sk did not open contextual help: {help}"
    );
    assert!(!w.picker().unwrap().shows_all_keymaps());
    assert!(keymap_rows(&w).any(|row| row.1.contains('n') && row.2 == "Q"));
    assert!(keymap_rows(&w).any(|row| row.2 == "Enter"));
    assert!(!keymap_rows(&w).any(|row| row.2 == "sf"));

    input(&mut w, Input::Control('c'));
    let restored = frame(&mut terminal, &mut w);
    assert!(
        restored.contains("Explorations") && restored.contains("current file"),
        "{restored}"
    );
    input(&mut w, Input::Char('Q'));
    assert!(!frame(&mut terminal, &mut w).contains("Explorations"));
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(
        w.document.snapshot().to_string(),
        "first line\nsecond line\n"
    );
    assert!(!w.should_quit);

    picker_keys(&mut w, "sr");
    assert_eq!(w.picker().unwrap().query(), "target");
    assert_eq!(labels(&w), ["target.txt"]);
}

#[test]
fn contextual_help_offers_only_actions_supported_while_results_are_pending() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = picker_project(dir.path());
    for (command, title, offers_file_actions) in [
        (":pisessions", "Pi sessions", false),
        (":files", "Git files", true),
    ] {
        // Don't run discovery: support must not depend on result readiness,
        // and we don't need to read any native Pi session storage.
        let _pending = request(keys(&mut w, command));
        assert!(w.picker().unwrap().title().contains(title));
        assert!(w.picker().unwrap().is_empty());
        input(&mut w, Input::Escape);
        open_keymaps(&mut w);
        assert!(keymap_rows(&w).any(|row| row.2 == "Enter"));
        for mapping in ["Ctrl-q", "Tab", "Ctrl-s", "Ctrl-v"] {
            assert_eq!(
                keymap_rows(&w).any(|row| row.1.contains('i') && row.2 == mapping),
                offers_file_actions,
                "{command}: {mapping}"
            );
        }
        input(&mut w, Input::Control('c'));
        assert!(w.picker().unwrap().title().contains(title));
        input(&mut w, Input::Control('c'));
    }
}

#[test]
fn file_picker_pins_filtered_paths_and_quickfix_visits_them_in_order() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let origin = dir.path().join("origin.txt");
    let first = dir.path().join("pin A: λ.txt");
    let second = dir.path().join("pin B.txt");
    for path in [&origin, &first, &second] {
        fs::write(path, "first line\nsecond line\n").unwrap();
    }
    let mut w = Workspace::open(&origin).unwrap();
    input(&mut w, Input::Char('j'));
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    let request = request(w.handle(Input::Paste("pin ".into())));
    assert!(!w.picker_accepts_synchronously(&Input::Control('q')));
    input(&mut w, Input::Control('q'));
    assert!(w.picker().is_some());
    let effect = w.finish_picker(request.run());
    complete(&mut w, effect);
    let mut terminal = Terminal::new(TestBackend::new(23, 2)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    input(&mut w, Input::Control('q'));
    assert_eq!(w.message, "Resize to view results");
    terminal.backend_mut().resize(80, 20);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(w.picker_accepts_synchronously(&Input::Control('q')));
    input(&mut w, Input::Control('q'));
    assert!(w.picker().is_none());
    assert_eq!(w.document.path(), Some(origin.as_path()));
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(w.layout_panes(80, 19).len(), 2);
    input(&mut w, Input::Char('Q'));
    assert_eq!(w.layout_panes(80, 19).len(), 1);
    assert!(!w.should_quit);
    open_keymaps(&mut w);
    input(&mut w, Input::Control('q'));
    assert_eq!(w.picker().unwrap().title(), "Keybindings");
    input(&mut w, Input::Control('c'));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('q'));
    assert_eq!(labels(&w), ["pin A: λ.txt", "pin B.txt"]);
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected first pinned file");
    };
    w.finish_open(open.read(None));
    assert_eq!(w.document.path(), Some(first.as_path()));
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
    input(&mut w, Input::Char(']'));
    let Some(Effect::Open(open)) = w.handle(Input::Char('q')) else {
        panic!("expected next pinned file");
    };
    w.finish_open(open.read(None));
    assert_eq!(w.document.path(), Some(second.as_path()));
}

fn mark_file_pair(w: &mut Workspace) {
    input(w, Input::Char('s'));
    input(w, Input::Char('F'));
    input(w, Input::Paste("mark-".into()));
    assert_eq!(labels(w), ["mark-a.txt", "mark-b.txt", "mark-c.txt"]);
    input(w, Input::Tab);
    input(w, Input::Down);
    input(w, Input::Tab);
}

#[test]
fn marked_files_open_as_buffers_without_opening_a_window_per_item() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.txt");
    let first = dir.path().join("mark-a.txt");
    for path in [
        &origin,
        &first,
        &dir.path().join("mark-b.txt"),
        &dir.path().join("mark-c.txt"),
    ] {
        fs::write(path, "first\nsecond\n").unwrap();
    }
    for accept in [Input::Enter, Input::Control('s'), Input::Control('v')] {
        let mut w = Workspace::open(&origin).unwrap();
        w.layout_panes(100, 25);
        input(&mut w, Input::Char('i'));
        input(&mut w, Input::Char('X'));
        input(&mut w, Input::Escape);
        let pane = w.active_pane();
        mark_file_pair(&mut w);
        input(&mut w, Input::Paste("c.txt".into()));
        assert_eq!(labels(&w), ["mark-c.txt"]); // The first mark is filtered out, not cleared.
        let Some(Effect::Open(open)) = w.handle(accept.clone()) else {
            panic!("expected batch open");
        };
        for c in "ddQ".chars() {
            assert!(w.handle(Input::Char(c)).is_none());
        }
        w.finish_open(open.read(None));
        assert!(!w.should_quit && w.picker().is_none());
        assert_eq!(w.document.path(), Some(first.as_path()));
        assert_eq!(w.active_pane() == pane, accept == Input::Enter);
        assert_eq!(w.pane_count(), if accept == Input::Enter { 1 } else { 2 });
        if accept != Input::Enter {
            let areas = w.layout_panes(100, 25);
            let area = |id| areas.iter().find(|(pane, _)| *pane == id).unwrap().1;
            let before = area(pane);
            let after = area(w.active_pane());
            assert_eq!(before.x == after.x, accept == Input::Control('s'));
            assert_eq!(before.y == after.y, accept == Input::Control('v'));
        }
        let effect = keys(&mut w, ":buffers");
        complete(&mut w, effect);
        let rows = labels(&w);
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows.iter().any(|row| row.ends_with("mark-c.txt")));
        assert!(!rows.iter().any(|row| row.ends_with("mark-b.txt")));
    }
}

#[test]
fn marks_pin_only_selected_rows_and_can_be_toggled_off() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["origin.txt", "mark-a.txt", "mark-b.txt", "mark-c.txt"] {
        fs::write(dir.path().join(name), "text\n").unwrap();
    }
    let mut w = Workspace::open(&dir.path().join("origin.txt")).unwrap();
    mark_file_pair(&mut w);
    assert_eq!(w.picker().unwrap().selection(), 0);
    input(&mut w, Input::Up); // Tab wrapped to the first row; go back to unmark the last.
    input(&mut w, Input::Tab);
    input(&mut w, Input::Control('q'));
    assert!(w.picker().is_none());
    input(&mut w, Input::Char('Q'));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('q'));
    assert_eq!(labels(&w), ["mark-a.txt"]);
}

#[test]
fn normal_q_closes_only_the_picker_and_insert_q_edits_the_query() {
    let mut w = Workspace::new(Document::from_text("unchanged\n"));
    let pane = w.active_pane();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char(' '));
    input(&mut w, Input::Char('Q'));
    assert_eq!(w.picker().unwrap().query(), "Q");
    input(&mut w, Input::Escape);
    input(&mut w, Input::Char('Q'));
    assert!(w.picker().is_none());
    assert_eq!(w.active_pane(), pane);
    assert!(!w.should_quit);
    assert!(!w.document.is_dirty());
}

#[test]
fn ranked_marks_keep_display_order_for_open_and_pin_even_when_filtered_out() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    let origin = dir.path().join("origin.txt");
    let first = dir.path().join("foo.txt");
    for path in [&origin, &first, &dir.path().join("aaafoo.txt")] {
        fs::write(path, "text\n").unwrap();
    }
    for via_quickfix in [false, true] {
        let mut w = Workspace::open(&origin).unwrap();
        let effect = keys(&mut w, ":files");
        complete(&mut w, effect);
        input(&mut w, Input::Paste("foo".into()));
        assert_eq!(labels(&w), ["foo.txt", "aaafoo.txt"]);
        input(&mut w, Input::Tab);
        input(&mut w, Input::Tab);
        input(&mut w, Input::Paste(" not present".into()));
        assert!(w.picker().unwrap().is_empty());
        if via_quickfix {
            input(&mut w, Input::Control('q'));
            input(&mut w, Input::Char('Q'));
            input(&mut w, Input::Char('s'));
            input(&mut w, Input::Char('q'));
            assert_eq!(labels(&w), ["foo.txt", "aaafoo.txt"]);
        }
        let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
            panic!("expected open");
        };
        w.finish_open(open.read(None));
        assert_eq!(w.document.path(), Some(first.as_path()));
    }
}

#[test]
fn split_fit_reserves_buffer_row_for_secondary_and_keeps_visible_quickfix() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("mark-a.txt");
    for name in ["mark-a.txt", "mark-b.txt", "mark-c.txt"] {
        fs::write(dir.path().join(name), "text\n").unwrap();
    }
    for with_quickfix in [false, true] {
        let mut w = Workspace::open(&first).unwrap();
        w.layout_panes(110, 24);
        if with_quickfix {
            input(&mut w, Input::Char('s'));
            input(&mut w, Input::Char('F'));
            input(&mut w, Input::Control('q'));
            input(&mut w, Input::Control('k'));
        } else {
            assert!(keys(&mut w, ":split").is_none());
            assert!(keys(&mut w, ":split").is_none());
        }
        mark_file_pair(&mut w);
        let Some(Effect::Open(open)) = w.handle(Input::Control('s')) else {
            panic!("expected batch open");
        };
        let reply = open.read(None);
        let height = if with_quickfix { 6 } else { 7 };
        let before = w.layout_panes(110, height);
        assert_eq!(before.len(), if with_quickfix { 2 } else { 3 });
        w.finish_open(reply);
        assert!(w.picker().is_some());
        assert_eq!(w.message, "Not enough room for another pane");
        assert_eq!(w.layout_panes(110, height), before);
        input(&mut w, Input::Control('c'));
        let effect = keys(&mut w, ":buffers");
        complete(&mut w, effect);
        assert_eq!(labels(&w).len(), 1);
    }
}

#[test]
fn replacing_pristine_scratch_does_not_reserve_a_buffer_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("target.txt");
    fs::write(&path, "file\n").unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    w.layout_panes(110, 24);
    let effect = keys(&mut w, &format!(":project {}", dir.path().display()));
    complete(&mut w, effect);
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('F'));
    input(&mut w, Input::Control('q'));
    input(&mut w, Input::Control('k'));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('F'));
    input(&mut w, Input::Tab);
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected marked open");
    };
    let reply = open.read(None);
    let before = w.layout_panes(110, 4);
    assert_eq!(before.len(), 2, "editor and Quickfix fit");
    w.finish_open(reply);
    assert!(w.picker().is_none());
    assert_eq!(w.document.path(), Some(path.as_path()));
    assert_eq!(w.layout_panes(110, 4), before);
    let effect = keys(&mut w, ":buffers");
    complete(&mut w, effect);
    assert_eq!(labels(&w).len(), 1, "empty scratch was retired");
}

#[test]
fn failed_canceled_and_resized_batches_leave_the_picker_and_buffer_list_intact() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["origin.txt", "mark-a.txt", "mark-b.txt", "mark-c.txt"] {
        fs::write(dir.path().join(name), "text\n").unwrap();
    }
    let origin = dir.path().join("origin.txt");
    for failure in ["missing", "canceled", "resized"] {
        let mut w = Workspace::open(&origin).unwrap();
        w.layout_panes(100, 22);
        mark_file_pair(&mut w);
        let Some(Effect::Open(open)) = w.handle(Input::Control('s')) else {
            panic!("expected batch open");
        };
        if failure == "missing" {
            fs::remove_file(dir.path().join("mark-c.txt")).unwrap();
        }
        let reply = open.read(None);
        if failure == "missing" {
            fs::write(dir.path().join("mark-c.txt"), "text\n").unwrap();
        } else if failure == "canceled" {
            input(&mut w, Input::Control('c'));
        } else {
            w.layout_panes(22, 2);
        }
        w.finish_open(reply);
        assert!(w.picker().is_some(), "{failure}");
        assert_eq!(w.pane_count(), 1);
        assert_eq!(w.document.path(), Some(origin.as_path()));
        input(&mut w, Input::Control('c'));
        let effect = keys(&mut w, ":buffers");
        complete(&mut w, effect);
        assert_eq!(labels(&w).len(), 1, "{failure}");
    }
}

#[test]
fn file_picker_owns_input_until_enter_or_split_open_lands() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.txt");
    let target = dir.path().join("target.txt");
    fs::write(&origin, "keep origin\n").unwrap();
    fs::write(&target, "edit target\n").unwrap();
    for accept in [Input::Enter, Input::Control('s'), Input::Control('v')] {
        let mut w = Workspace::open(&origin).unwrap();
        w.layout_panes(80, 24);
        input(&mut w, Input::Char('s'));
        input(&mut w, Input::Char('F'));
        input(&mut w, Input::Paste("target.txt".into()));
        let Some(Effect::Open(open)) = w.handle(accept.clone()) else {
            panic!("expected open");
        };
        for c in "ddQ".chars() {
            assert!(w.handle(Input::Char(c)).is_none());
        }
        assert!(!w.should_quit);
        assert_eq!(w.document.snapshot().to_string(), "keep origin\n");
        w.finish_open(open.read(None));
        assert!(w.picker().is_none());
        assert_eq!(w.document.path(), Some(target.as_path()));
        assert_eq!(w.pane_count(), if accept == Input::Enter { 1 } else { 2 });
        input(&mut w, Input::Char('x'));
        assert_eq!(w.document.snapshot().to_string(), "dit target\n");
    }
}

#[test]
fn picker_failed_and_canceled_opens_keep_the_origin_behind_the_picker() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.txt");
    let target = dir.path().join("target.txt");
    fs::write(&origin, "keep origin\n").unwrap();
    fs::write(&target, "target\n").unwrap();
    let mut w = Workspace::open(&origin).unwrap();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('F'));
    input(&mut w, Input::Paste("target.txt".into()));
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected open");
    };
    let late_success = open.read(None);
    input(&mut w, Input::Escape);
    assert_eq!(w.picker().unwrap().query(), "target.txt");
    fs::remove_file(&target).unwrap();
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected open");
    };
    w.finish_open(late_success);
    assert_eq!(w.document.path(), Some(origin.as_path()));
    assert!(w.picker_opening());
    w.finish_open(open.read(None));
    assert!(w.message.contains("Cannot open document"));
    assert_eq!(w.picker().unwrap().query(), "target.txt");
    for c in "ddQ".chars() {
        input(&mut w, Input::Char(c));
    }
    assert!(!w.should_quit);
    assert_eq!(w.document.snapshot().to_string(), "keep origin\n");
}

#[test]
fn failed_loaded_buffer_split_keeps_picker_in_control() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.txt");
    let target = dir.path().join("target.txt");
    fs::write(&origin, "keep origin\n").unwrap();
    fs::write(&target, "target\n").unwrap();
    let mut w = Workspace::open(&target).unwrap();
    let Some(Effect::Open(open)) = keys(&mut w, &format!(":e {}", origin.display())) else {
        panic!("expected open");
    };
    w.finish_open(open.read(None));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char(' '));
    input(&mut w, Input::Paste("target.txt".into()));
    w.layout_panes(2, 1);
    input(&mut w, Input::Control('v'));
    assert_eq!(w.message, "Not enough room for another pane");
    for c in "ddQ".chars() {
        input(&mut w, Input::Char(c));
    }
    assert!(w.picker().is_some());
    assert!(!w.should_quit);
    assert_eq!(w.document.snapshot().to_string(), "keep origin\n");
}

#[test]
fn keymaps_rank_literal_actions_without_changing_regex_or_empty_order() {
    let mut w = Workspace::new(Document::from_text(""));
    open_keymaps(&mut w);
    let original: Vec<_> = labels(&w).into_iter().map(str::to_owned).collect();

    input(&mut w, Input::Paste("save".into()));
    assert_eq!(labels(&w)[0], ":w");
    let rows = labels(&w);
    assert!(rows.contains(&":pi") && rows.contains(&":renamereview"));

    input(&mut w, Input::Control('u'));
    assert_eq!(labels(&w), original);
    input(&mut w, Input::Paste(":w".into()));
    assert_eq!(labels(&w)[0], ":w");

    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().filter_mode(), "Regex");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("^:pi$|^:w$".into()));
    assert_eq!(labels(&w), [":pi", ":w"]);

    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().filter_mode(), "Exact");
    input(&mut w, Input::Control('u'));
    assert_eq!(labels(&w), original);
    input(&mut w, Input::Paste("save".into()));
    assert_eq!(labels(&w)[0], ":w");
}

#[test]
fn keymaps_scope_switch_keeps_filter_and_enter_never_executes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    fs::write(&path, "first\nsecond").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    open_keymaps(&mut w);
    assert!(keymap_rows(&w).any(|row| row == ("File buffer", "n", "sf", "")));
    assert!(keymap_rows(&w).any(|row| row == ("File buffer", "i", "Ctrl-w", "")));
    assert!(keymap_rows(&w).any(|row| row == ("File buffer", "nv", "j", "")));
    assert!(keymap_rows(&w).any(|row| row == ("File buffer", "nv", "k", "")));
    assert!(keymap_rows(&w).all(|row| row.0 == "File buffer" && !matches!(row.2, "gj" | "gk")));
    input(&mut w, Input::Paste("Down Arrow".into()));
    input(&mut w, Input::Enter);
    assert_eq!(w.picker().unwrap().query(), "Down Arrow");
    assert_eq!(w.cursor_line(), 0);
    assert!(w.message.is_empty());

    input(&mut w, Input::Control('g'));
    assert!(w.picker().unwrap().shows_all_keymaps());
    assert!(keymap_rows(&w).any(|row| row == ("Picker", "niv", "Down Arrow", "Ctrl-j")));
    assert!(keymap_rows(&w).any(|row| row == ("Terminal buffer", "nv", "Down Arrow", "j")));
    assert!(keymap_rows(&w).any(|row| row == ("File buffer", "nv", "Down Arrow", "")));
    assert_eq!(w.picker().unwrap().query(), "Down Arrow");
    input(&mut w, Input::Escape);
    input(&mut w, Input::Control('g'));
    assert!(!w.picker().unwrap().shows_all_keymaps());
    assert!(keymap_rows(&w).all(|row| row.0 == "File buffer"));
    input(&mut w, Input::Control('c'));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('r'));
    assert_eq!(w.picker().unwrap().query(), "Down Arrow");
    assert!(keymap_rows(&w).all(|row| row.0 == "File buffer"));
}

#[test]
fn keymaps_from_terminal_and_search_restore_the_invoking_input() {
    let mut w = Workspace::new(Document::from_text("first\nsecond"));
    let _ = keys(&mut w, ":term");
    assert!(w.terminal_input_mode());
    w.handle(Input::Char('s'));
    w.handle(Input::Char('k'));
    assert!(w.picker().is_none());
    input(&mut w, Input::Control('/'));
    open_keymaps(&mut w);
    assert!(keymap_rows(&w).all(|row| row.0 == "Terminal buffer"));
    assert!(keymap_rows(&w).any(|row| row == ("Terminal buffer", "t", "Ctrl-_", "Ctrl-/")));
    assert!(!keymap_rows(&w).any(|row| row.2 == "x"));
    input(&mut w, Input::Control('c'));
    assert!(!w.terminal_input_mode());

    let mut w = Workspace::new(Document::from_text("first\nsecond"));
    input(&mut w, Input::Char('/'));
    let Some(Effect::Search(request)) = w.handle(Input::Paste("second".into())) else {
        panic!("expected search work")
    };
    w.finish_search(den::workspace::SearchWorker::default().run(request));
    input(&mut w, Input::Escape);
    assert_eq!(w.cursor_line(), 1);
    open_keymaps(&mut w);
    assert!(keymap_rows(&w).all(|row| row.0 == "Local search"));
    assert!(keymap_rows(&w).any(|row| row.2 == "Ctrl-t"));
    assert!(!keymap_rows(&w).any(|row| row.2 == "sf"));
    input(&mut w, Input::Control('c'));
    assert_eq!(w.prompt().unwrap().text, "second");
    assert_eq!(w.cursor_line(), 1);
    input(&mut w, Input::Escape);
    assert_eq!(w.cursor_line(), 0);
}

#[test]
fn open_buffers_shows_membership_and_distinguishes_focus_from_show_here() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.txt");
    let second = dir.path().join("second.txt");
    fs::write(&first, "one\ntwo\n").unwrap();
    fs::write(&second, "other").unwrap();
    let mut w = Workspace::open(&first).unwrap();
    let first_window = w.active_pane();
    input(&mut w, Input::Char('j'));
    let Some(Effect::Open(request)) = keys(&mut w, &format!(":tabnew {}", second.display())) else {
        panic!("expected tab open");
    };
    w.finish_open(request.read(None));
    let second_window = w.active_pane();
    let show = |w: &mut Workspace| {
        let effect = keys(w, ":buffers");
        complete(w, effect);
    };
    show(&mut w);
    assert_eq!(w.picker().unwrap().len(), 2);
    input(&mut w, Input::Paste("first.txt".into()));
    assert!(w.picker_accepts_synchronously(&Input::Control('o')));
    input(&mut w, Input::Control('o'));
    assert_eq!(w.active_pane(), first_window);
    assert_eq!(w.cursor_line(), 1);
    assert!(w.picker().is_none());
    input(&mut w, Input::Char('g'));
    input(&mut w, Input::Char('t'));
    assert_eq!(w.active_pane(), second_window);
    input(&mut w, Input::Char(']'));
    input(&mut w, Input::Char('b'));
    assert_eq!(w.document.path(), Some(second.as_path()));
    show(&mut w);
    input(&mut w, Input::Paste("first.txt".into()));
    input(&mut w, Input::Enter);
    assert_eq!(w.active_pane(), second_window);
    assert_eq!(w.document.path(), Some(first.as_path()));
    show(&mut w);
    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let frame: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(frame.contains("[1*,2*]"), "{frame}");
    assert!(frame.contains("[2]"));
    input(&mut w, Input::Paste("second.txt".into()));
    input(&mut w, Input::Control('o'));
    assert!(w.message.contains("no window"));
    assert!(w.picker().is_some());
    input(&mut w, Input::Enter);
    assert_eq!(w.document.path(), Some(second.as_path()));
}

#[test]
fn keymaps_park_picker_query_selection_and_in_flight_filter() {
    let mut w = Workspace::new(Document::from_text("first\nsecond"));
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char(' '));
    let pending = request(w.handle(Input::Paste("No Name".into())));
    input(&mut w, Input::Escape);
    open_keymaps(&mut w);
    assert!(keymap_rows(&w).all(|row| matches!(row.0, "Picker" | "Open buffers")));
    assert!(keymap_rows(&w).any(|row| row.0 == "Open buffers" && row.2 == "Ctrl-o"));
    assert!(keymap_rows(&w).any(|row| row.2 == "Ctrl-j"));
    assert!(!keymap_rows(&w).any(|row| row.2 == "sf"));
    assert!(w.finish_picker(pending.run()).is_none());
    input(&mut w, Input::Control('c'));
    assert_eq!(w.picker().unwrap().title(), "Open buffers");
    assert_eq!(w.picker().unwrap().query(), "No Name");
    assert_eq!(
        w.picker().unwrap().query_view().mode,
        den::editing::Mode::Normal
    );
    assert_eq!(w.picker().unwrap().len(), 1);
}

#[test]
fn keymap_headers_show_context_only_in_all_view_and_fit_tiny_frames() {
    let mut w = Workspace::new(Document::from_text("first"));
    open_keymaps(&mut w);
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let local = frame(&mut terminal, &mut w);
    input(&mut w, Input::Enter);
    let example = frame(&mut terminal, &mut w);
    assert!(example.contains("Example: Normal"));
    assert!(example.contains("Ctrl-c: return to File buffer"));
    input(&mut w, Input::Enter);
    assert!(!frame(&mut terminal, &mut w).contains("Example:"));
    let title = local
        .lines()
        .find(|line| line.contains("Keymaps:"))
        .unwrap();
    assert!(title.contains("Keymaps: File buffer"));
    assert!(!title.contains("Ctrl-g"));
    let headers = local
        .lines()
        .find(|line| line.contains("Alias for"))
        .unwrap();
    assert!(!headers.contains("Context"));
    assert!(headers.find("Mode").unwrap() < headers.find("Mapping").unwrap());
    assert!(headers.find("Mapping").unwrap() < headers.find("Alias for").unwrap());
    assert!(headers.find("Alias for").unwrap() < headers.find("Description").unwrap());
    input(&mut w, Input::Control('g'));
    let all = frame(&mut terminal, &mut w);
    let title = all.lines().find(|line| line.contains("Keymaps:")).unwrap();
    assert!(title.contains("Keymaps: All contexts"));
    assert!(!title.contains("Ctrl-g"));
    assert!(
        all.lines()
            .any(|line| line.contains("Alias for") && line.contains("Context"))
    );
    terminal.backend_mut().resize(12, 4);
    frame(&mut terminal, &mut w);
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn git_index_and_visible_untracked_files_use_one_snapshot_and_open_original_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo\n");
    fs::create_dir_all(root.join("src")).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), "*.tmp\n.hidden.py\n").unwrap();
    fs::write(root.join("skip.tmp"), "ignore").unwrap();
    fs::write(root.join(".hidden.py"), "tracked anyway").unwrap();
    fs::write(root.join("src/main.rs"), "origin").unwrap();
    fs::write(root.join("new.py"), "fresh").unwrap();
    // macOS filesystems can reject invalid UTF-8 names; exercise a newline there.
    let odd_name = if cfg!(target_os = "linux") {
        OsStr::from_bytes(b"odd\nfile\xff.txt")
    } else {
        OsStr::new("odd\nfileX.txt")
    };
    let odd_label = odd_name.to_string_lossy();
    let odd = root.join(odd_name);
    fs::write(&odd, "raw path").unwrap();
    git(&root, &["add", "-f", ".hidden.py", "src/main.rs"]);
    let mut w = Workspace::open(&root.join("src/main.rs")).unwrap();
    w.layout_panes(80, 24);
    let pane = w.active_pane();
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    let names = labels(&w);
    assert!(names.contains(&".hidden.py"));
    assert!(names.contains(&"new.py"));
    assert!(names.contains(&"src/main.rs"));
    assert!(names.contains(&odd_label.as_ref()));
    assert!(!names.contains(&"skip.tmp"));
    fs::write(root.join("late.py"), "not in snapshot").unwrap();

    assert_eq!(w.picker().unwrap().filter_mode(), "Fuzzy");
    input(&mut w, Input::Paste(".py$ !hidden".into()));
    assert_eq!(labels(&w), ["new.py"]);
    input(&mut w, Input::Control('r'));
    assert_eq!(w.picker().unwrap().query(), ".py$ !hidden");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("[".into()));
    assert!(
        w.picker()
            .unwrap()
            .status()
            .unwrap()
            .contains("Invalid pattern")
    );
    assert!(w.handle(Input::Enter).is_none());
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste(r"^odd\nfile.\.txt$".into()));
    assert_eq!(labels(&w), [odd_label.as_ref()]);
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().filter_mode(), "Exact");
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), ".py$ !hidden");
    assert_eq!(labels(&w), ["new.py"]);
    input(&mut w, Input::Control('r'));
    assert_eq!(w.picker().unwrap().query(), r"^odd\nfile.\.txt$");
    let Some(Effect::Open(open)) = w.handle(Input::Control('v')) else {
        panic!("expected open")
    };
    w.finish_open(open.read(None));
    assert!(w.picker().is_none());
    assert_eq!(w.pane_count(), 2);
    assert_ne!(w.active_pane(), pane);
    assert_eq!(
        w.document.path(),
        Some(odd.canonicalize().unwrap().as_path())
    );
    assert_eq!(w.document.snapshot().to_string(), "raw path");

    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    assert!(labels(&w).contains(&"late.py"));
    assert_eq!(w.picker().unwrap().filter_mode(), "Fuzzy");
    assert!(w.picker().unwrap().query().is_empty());
    input(&mut w, Input::Paste("src/main.rs".into()));
    fs::remove_file(root.join("src/main.rs")).unwrap();
    let Some(Effect::Open(open)) = w.handle(Input::Enter) else {
        panic!("expected open")
    };
    w.finish_open(open.read(None));
    assert_eq!(w.document.snapshot().to_string(), "raw path");
    assert!(w.message.contains("Cannot open document"));
}

#[test]
fn exact_picker_filter_is_literal_and_uses_smart_case_with_an_override() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    let origin = repo.path().join("foo.bar");
    for name in ["foo.bar", "prefix_Foo.bar.txt", "fooXbar"] {
        fs::write(repo.path().join(name), "").unwrap();
    }
    let mut w = Workspace::open(&origin).unwrap();
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    input(&mut w, Input::Control('t'));
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().filter_mode(), "Exact");
    input(&mut w, Input::Paste("foo.bar".into()));
    assert_eq!(labels(&w), ["foo.bar", "prefix_Foo.bar.txt"]);
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste(r"\Cfoo.bar".into()));
    assert_eq!(labels(&w), ["foo.bar"]);
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), r"\Cfoo.bar");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("fbar".into()));
    assert_eq!(labels(&w).len(), 3);
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), "fbar");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste(r"(?i)^foo.bar$".into()));
    assert_eq!(labels(&w), ["foo.bar", "fooXbar"]);
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), r"\Cfoo.bar");
    w.handle(Input::Control('c'));
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    for _ in 0..3 {
        assert!(w.picker().unwrap().query().is_empty());
        input(&mut w, Input::Control('t'));
    }
}

#[test]
fn document_picker_routes_by_id_and_rejects_stale_work() {
    let mut w = Workspace::new(Document::from_text("original"));
    w.layout_panes(80, 24);
    let original = w.active_document_id();
    assert!(keys(&mut w, ":new").is_none());
    let other_pane = w.active_pane();
    let other = w.active_document_id();
    w.handle(Input::Char('i'));
    w.handle(Input::Paste("dirty unnamed".into()));
    w.handle(Input::Escape);
    assert!(keys(&mut w, ":bp").is_none());
    assert_eq!(w.active_document_id(), original);
    let first = request(keys(&mut w, ":buffers"));
    let second = request(w.handle(Input::Paste(format!("{other}]"))));
    assert!(w.finish_picker(first.run()).is_none());
    assert!(labels(&w).is_empty());
    assert!(w.finish_picker(second.run()).is_none());
    assert_eq!(labels(&w), [format!("[No Name {other}]")]);
    assert!(w.handle(Input::Enter).is_none());
    assert_eq!(w.active_pane(), other_pane);
    assert_eq!(w.active_document_id(), other);
    assert_eq!(w.document.snapshot().to_string(), "dirty unnamed");
    assert!(w.document.is_dirty());

    let stale = request(keys(&mut w, ":buffers"));
    w.handle(Input::Escape);
    assert_eq!(
        w.picker().unwrap().query_view().mode,
        den::editing::Mode::Normal
    );
    w.handle(Input::Escape);
    let fresh = request(keys(&mut w, ":buffers"));
    assert!(w.finish_picker(stale.run()).is_none());
    assert!(labels(&w).is_empty());
    assert!(w.finish_picker(fresh.run()).is_none());
    assert_eq!(labels(&w).len(), 2);
    w.handle(Input::Down);
    assert_eq!(w.picker().unwrap().selection(), 1);
    w.handle(Input::Control('c'));
    assert_eq!(w.active_pane(), other_pane);
}

#[test]
fn picker_query_editing_refilters_only_on_text_changes_and_restores_each_cursor() {
    let mut w = Workspace::new(Document::from_text(""));
    let effect = keys(&mut w, ":buffers");
    complete(&mut w, effect);
    input(&mut w, Input::Paste("Name stale".into()));
    assert!(labels(&w).is_empty());
    input(&mut w, Input::Control('w'));
    assert_eq!(w.picker().unwrap().query(), "Name ");
    assert_eq!(labels(&w).len(), 1);
    assert!(w.handle(Input::Control('a')).is_none());
    assert_eq!(labels(&w).len(), 1);
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), "Name ");
    input(&mut w, Input::Control('u'));
    input(&mut w, Input::Paste("Name$".into()));
    input(&mut w, Input::Control('t'));
    input(&mut w, Input::Control('t'));
    assert_eq!(w.picker().unwrap().query(), "Name ");
    assert_eq!(w.picker().unwrap().query_cursor(), 0);
    input(&mut w, Input::Paste("No ".into()));
    assert_eq!(w.picker().unwrap().query(), "No Name ");
    assert_eq!(labels(&w).len(), 1);
}

#[test]
fn neovim_picker_keys_open_or_seed_the_existing_pickers() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    let first = repo.path().join("main.py");
    fs::write(&first, "original").unwrap();
    fs::write(repo.path().join("tests.py"), "").unwrap();
    fs::write(repo.path().join("init.lua"), "").unwrap();
    let mut w = Workspace::open(&first).unwrap();

    for (sequence, query, expected) in [
        ("sf", "", vec!["init.lua", "main.py", "tests.py"]),
        ("stp", "!tests .py", vec!["main.py"]),
        ("stP", "tests .py", vec!["tests.py"]),
        ("stl", ".lua", vec!["init.lua"]),
    ] {
        for c in sequence.chars() {
            input(&mut w, Input::Char(c));
        }
        assert_eq!(w.picker().unwrap().query(), query);
        assert_eq!(w.picker().unwrap().filter_mode(), "Fuzzy");
        assert_eq!(labels(&w), expected);
        w.handle(Input::Control('c'));
    }
    for c in "s ".chars() {
        input(&mut w, Input::Char(c));
    }
    assert_eq!(w.picker().unwrap().title(), "Open buffers");
    w.handle(Input::Control('c'));

    for c in "st".chars() {
        input(&mut w, Input::Char(c));
    }
    w.handle(Input::Escape);
    assert!(w.handle(Input::Char('l')).is_none());
    assert_eq!(w.view.cursor, 1);
    assert!(w.picker().is_none());
    w.handle(Input::Char('i'));
    for c in "sf".chars() {
        assert!(w.handle(Input::Char(c)).is_none());
    }
    assert!(w.picker().is_none());
    assert_eq!(w.document.snapshot().to_string(), "osfriginal");
}

#[test]
fn selection_moves_within_scrolled_picker_before_the_list_scrolls_again() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    for number in 0..10 {
        fs::write(repo.path().join(format!("file-{number}.txt")), "").unwrap();
    }
    let mut w = Workspace::open(&repo.path().join("file-0.txt")).unwrap();
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    let mut terminal = Terminal::new(TestBackend::new(80, 11)).unwrap();
    let mut render_rows = |w: &mut Workspace| {
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (4..8)
            .map(|y| {
                let label: String = (5..15).map(|x| buffer[(x, y)].symbol()).collect();
                let marker = if buffer[(2, y)].bg == Color::Rgb(0x49, 0x4d, 0x64) {
                    "> "
                } else {
                    "  "
                };
                format!("{marker}{label}")
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        render_rows(&mut w),
        [
            "> file-0.txt",
            "  file-1.txt",
            "  file-2.txt",
            "  file-3.txt"
        ]
    );
    for (key, row) in [
        (Input::Up, 9),
        (Input::Down, 0),
        (Input::Control('k'), 9),
        (Input::Control('j'), 0),
    ] {
        w.handle(key);
        assert_eq!(w.picker().unwrap().selection(), row);
        render_rows(&mut w);
    }
    for _ in 0..5 {
        w.handle(Input::Down);
        render_rows(&mut w);
    }
    assert_eq!(
        render_rows(&mut w),
        [
            "  file-2.txt",
            "  file-3.txt",
            "  file-4.txt",
            "> file-5.txt"
        ]
    );
    w.handle(Input::Up);
    assert_eq!(
        render_rows(&mut w),
        [
            "  file-2.txt",
            "  file-3.txt",
            "> file-4.txt",
            "  file-5.txt"
        ]
    );
    for _ in 0..3 {
        w.handle(Input::Up);
        render_rows(&mut w);
    }
    assert_eq!(
        render_rows(&mut w),
        [
            "> file-1.txt",
            "  file-2.txt",
            "  file-3.txt",
            "  file-4.txt"
        ]
    );
    w.handle(Input::Down);
    assert_eq!(
        render_rows(&mut w),
        [
            "  file-1.txt",
            "> file-2.txt",
            "  file-3.txt",
            "  file-4.txt"
        ]
    );
    input(&mut w, Input::Paste("file-9.txt".into()));
    assert_eq!(render_rows(&mut w)[0], "> file-9.txt");
}

#[test]
fn picker_mutes_directories_and_highlights_the_full_selected_row() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    fs::create_dir(repo.path().join("src")).unwrap();
    let first = repo.path().join("src/a.rs");
    fs::write(&first, "").unwrap();
    fs::write(repo.path().join("src/b.rs"), "").unwrap();
    let mut w = Workspace::open(&first).unwrap();
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);

    let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let buffer = terminal.backend().buffer();
    for y in [4, 5] {
        assert_eq!(buffer[(5, y)].symbol(), "s");
        assert_eq!(buffer[(5, y)].fg, Color::Rgb(0x6e, 0x73, 0x8d));
        assert_eq!(buffer[(9, y)].fg, Color::Rgb(0xca, 0xd3, 0xf5));
        assert!(!buffer[(9, y)].modifier.contains(Modifier::REVERSED));
    }
    assert_eq!(buffer[(9, 4)].symbol(), "a");
    assert!(buffer[(9, 4)].modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(77, 4)].symbol(), " ");
    assert!((2..78).all(|x| buffer[(x, 4)].bg == Color::Rgb(0x49, 0x4d, 0x64)));
    assert!((2..78).all(|x| buffer[(x, 5)].bg == Color::Rgb(0x1e, 0x20, 0x30)));
}

#[test]
fn previews_follow_selection_and_never_replace_unsaved_buffer_text() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "-q"]);
    let first = repo.path().join("a.rs");
    fs::write(&first, "fn saved_marker() {}\n").unwrap();
    fs::write(repo.path().join("b.rs"), "fn second_marker() {}\n").unwrap();
    let mut w = Workspace::open(&first).unwrap();
    w.handle(Input::Char('i'));
    w.handle(Input::Paste("// unsaved_marker\n".into()));
    w.handle(Input::Escape);
    let effect = keys(&mut w, ":files");
    complete(&mut w, effect);
    let stale = w.next_picker_preview().unwrap().run();
    w.handle(Input::Down);
    let current = w.next_picker_preview().unwrap().run();
    w.finish_picker_preview(current);
    w.finish_picker_preview(stale);

    let mut terminal = Terminal::new(TestBackend::new(135, 35)).unwrap();
    let mut capture = |w: &mut Workspace| {
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (4..30)
            .map(|y| {
                (68..127)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let preview = capture(&mut w);
    assert!(preview.contains("fn second_marker"));
    assert!(!preview.contains("saved_marker"));
    w.handle(Input::Control('c'));
    let effect = keys(&mut w, ":buffers");
    complete(&mut w, effect);
    let response = w.next_picker_preview().unwrap().run();
    w.finish_picker_preview(response);
    let preview = capture(&mut w);
    assert!(preview.contains("// unsaved_marker"));
    assert!(preview.contains("fn saved_marker"));
    assert_eq!(
        fs::read_to_string(&first).unwrap(),
        "fn saved_marker() {}\n"
    );
    assert!(w.document.is_dirty());
}

#[test]
fn picker_query_mode_appears_only_in_the_bottom_status_line() {
    let mut w = Workspace::new(Document::from_text(""));
    let effect = keys(&mut w, ":buffers");
    complete(&mut w, effect);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

    for (key, mode, filter) in [
        (None, "INSERT", "Fuzzy"),
        (Some(Input::Escape), "NORMAL", "Fuzzy"),
        (Some(Input::Char('v')), "VISUAL", "Fuzzy"),
        (Some(Input::Control('t')), "INSERT", "Regex"),
        (Some(Input::Control('t')), "INSERT", "Exact"),
        (Some(Input::Control('t')), "VISUAL", "Fuzzy"),
    ] {
        if let Some(key) = key {
            input(&mut w, key);
        }
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        assert!(row(23).starts_with(&format!(" {mode} · {filter}  ")));
        assert_eq!(w.picker().unwrap().filter_mode(), filter);
        assert!((0..23).any(|y| row(y).contains(filter)));
        assert!((0..23).all(|y| {
            let text = row(y);
            ["NORMAL", "INSERT", "VISUAL"]
                .iter()
                .all(|mode| !text.contains(mode))
        }));
    }
}

#[test]
fn file_picker_shows_every_filter_mode_even_without_room_for_a_badge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    fs::write(&path, "text\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    input(&mut w, Input::Char('s'));
    input(&mut w, Input::Char('F'));
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    for mode in ["Fuzzy", "Regex", "Exact"] {
        terminal.backend_mut().resize(80, 14);
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let title = terminal
            .backend()
            .buffer()
            .content()
            .chunks(80)
            .take(13)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .find(|row| row.contains("Files"))
            .unwrap();
        assert!(title.contains(mode), "{title}");

        terminal.backend_mut().resize(14, 4);
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let status: String = (0..14)
            .map(|x| terminal.backend().buffer()[(x, 3)].symbol())
            .collect();
        assert!(status.contains(mode) && status.ends_with("1:1"), "{status}");
        input(&mut w, Input::Control('t'));
    }
}

#[test]
fn overlay_renders_on_top_without_rearranging_panes_and_handles_tiny_frames() {
    let mut w = Workspace::new(Document::from_text("visible document"));
    let before = w.layout_panes(80, 23);
    let effect = keys(&mut w, ":buffers");
    complete(&mut w, effect);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("Buffers"));
    assert!(text.contains("No Name"));
    assert!(text.contains("visible document"));
    assert_eq!(w.layout_panes(80, 23), before);
    for (width, height, x, y, overlay_width, overlay_height) in [
        (80, 24, 1, 1, 78, 21),    // Narrow and short: nearly all the editing area.
        (100, 42, 9, 4, 82, 33),   // Narrow and tall: 80 content columns plus borders.
        (128, 40, 4, 3, 120, 32),  // Wide: honor the 120-column minimum.
        (200, 60, 20, 5, 160, 48), // Spacious: scale to 80% in both dimensions.
    ] {
        terminal.backend_mut().resize(width, height);
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(x, y)].symbol(), "╭");
        assert_eq!(buffer[(x + overlay_width - 1, y)].symbol(), "╮");
        assert_eq!(buffer[(x, y + overlay_height - 1)].symbol(), "╰");
        assert_eq!(
            buffer[(x + overlay_width - 1, y + overlay_height - 1)].symbol(),
            "╯"
        );
        if width >= 120 {
            let split = x + overlay_width / 2;
            assert_eq!(buffer[(split - 1, y)].symbol(), "╮");
            assert_eq!(buffer[(split, y)].symbol(), "╭");
            assert_eq!(buffer[(0, 0)].bg, Color::Rgb(21, 23, 34));
        } else {
            assert_eq!(buffer[(x + 1, y + 2)].symbol(), "─");
            assert_eq!(buffer[(0, 0)].bg, Color::Rgb(36, 39, 58));
        }
        assert_eq!(buffer[(1, height - 1)].symbol(), "I"); // Status isn't covered.
    }
    for (width, height) in [(1, 1), (2, 2), (4, 4)] {
        terminal.backend_mut().resize(width, height);
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
    }
}
