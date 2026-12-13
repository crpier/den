use den::{
    editing::Input,
    workspace::{Effect, SavedFilePosition, Workspace},
};
use std::{fs, path::Path, process::Command};

fn git_init(dir: &Path) {
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .unwrap()
            .success()
    );
}

fn input(w: &mut Workspace, input: Input) {
    let mut effect = w.handle(input);
    while let Some(next) = effect {
        effect = match next {
            Effect::Picker(request) => w.finish_picker(request.run()),
            Effect::Open(request) => {
                w.finish_open(request.read(None));
                None
            }
            _ => panic!("unexpected effect"),
        };
    }
}

fn keys(w: &mut Workspace, text: &str) {
    for ch in text.chars() {
        input(
            w,
            match ch {
                '\n' => Input::Enter,
                '\x1b' => Input::Escape,
                _ => Input::Char(ch),
            },
        );
    }
}

#[test]
fn bookmark_slots_are_per_project_and_picker_moves_and_removes_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    git_init(&root);
    git_init(&elsewhere);
    let other = elsewhere.join("other.txt");
    for path in [&a, &b, &other] {
        fs::write(path, "text").unwrap();
    }
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "\x1bmmmm");
    keys(&mut w, &format!(":e {}\nmm", b.display()));
    keys(&mut w, &format!(":e {}\nma", other.display()));
    assert_eq!(w.document.path(), Some(other.as_path()));
    assert_eq!(w.message, "No project bookmark in slot 1");
    keys(&mut w, &format!(":e {}\nmq\x1bJ", b.display()));
    let picker = w.picker().unwrap();
    assert_eq!(picker.label(0), Some("1  b.txt"));
    assert_eq!(picker.label(picker.selection()), Some("2  a.txt"));
    keys(&mut w, " bdd0"); // The retired suffix cannot arm bookmark removal.
    assert_eq!(w.picker().unwrap().len(), 2);
    keys(&mut w, "dd");
    assert_eq!(w.picker().unwrap().len(), 1);
    keys(&mut w, "\x1bma");
    assert_eq!(w.document.path(), Some(b.as_path()));
    let bookmarks = w
        .bookmark_changes()
        .into_iter()
        .map(|change| change.after)
        .collect();
    let mut restarted = Workspace::open(&a).unwrap();
    restarted.restore_bookmarks(bookmarks);
    keys(&mut restarted, "\x1bma");
    assert_eq!(restarted.document.path(), Some(b.as_path()));
}

#[test]
fn hidden_bookmarks_cannot_be_removed_or_reordered() {
    use den::terminal_ui;
    use ratatui::{Terminal, backend::TestBackend};
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, &format!("mm:e {}\nmmmq\x1b", b.display()));
    let mut terminal = Terminal::new(TestBackend::new(23, 2)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    for action in ["J", "K", "dd"] {
        keys(&mut w, action);
        assert_eq!(w.message, "Resize to view results");
    }
    let picker = w.picker().unwrap();
    assert_eq!(picker.len(), 2);
    assert_eq!(picker.label(0), Some("1  a.txt"));
    assert_eq!(picker.label(1), Some("2  b.txt"));
}

#[test]
fn visiting_a_project_scopes_only_its_file_picker() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("den_visit_a");
    let b = dir.path().join("den_visit_b");
    for (root, file) in [(&a, "alpha.txt"), (&b, "beta.txt")] {
        fs::create_dir(root).unwrap();
        git_init(root);
        fs::write(root.join(file), file).unwrap();
    }
    let mut w = Workspace::open(&b.join("beta.txt")).unwrap();
    keys(
        &mut w,
        &format!(":e {}\nspden_visit_b\n", a.join("alpha.txt").display()),
    );
    assert_eq!(w.picker().unwrap().label(0), Some("beta.txt"));
    input(&mut w, Input::Control('c'));
    keys(&mut w, "spden_visit_b");
    input(&mut w, Input::Control('c'));
    keys(&mut w, "sr");
    assert_eq!(w.picker().unwrap().query(), "den_visit_b");
    keys(&mut w, "\n\n:e ");
    keys(&mut w, &format!("{}\nsf", a.join("alpha.txt").display()));
    assert_eq!(w.picker().unwrap().label(0), Some("alpha.txt"));
    input(&mut w, Input::Control('c'));
    keys(
        &mut w,
        &format!(":project {}\nspden_visit_b\n\nsf", a.display()),
    );
    assert_eq!(w.picker().unwrap().label(0), Some("alpha.txt"));
}

#[test]
fn vanished_project_keeps_picker_in_control() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("vanishing_checkout");
    fs::create_dir(&repo).unwrap();
    git_init(&repo);
    let target = repo.join("visited.txt");
    let origin = dir.path().join("origin.txt");
    fs::write(&target, "target").unwrap();
    fs::write(&origin, "keep origin\n").unwrap();
    let mut w = Workspace::open(&target).unwrap();
    keys(
        &mut w,
        &format!(":e {}\nspvanishing_checkout", origin.display()),
    );
    assert_eq!(w.picker().unwrap().len(), 1);
    fs::rename(&repo, dir.path().join("moved")).unwrap();
    input(&mut w, Input::Enter);
    assert_eq!(w.message, "Project directory is no longer available");
    keys(&mut w, "ddQ");
    assert!(w.picker().is_some());
    assert!(!w.should_quit);
    assert_eq!(w.document.snapshot().to_string(), "keep origin\n");
}

#[test]
fn bookmark_delete_operator_still_edits_a_query_with_a_motion() {
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    let path = dir.path().join("target.txt");
    fs::write(&path, "target").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "mmmqtarget\x1b0dw");
    let picker = w.picker().unwrap();
    assert_eq!(picker.query(), "");
    assert_eq!(picker.len(), 1);
    keys(&mut w, "u0d$");
    assert_eq!(w.picker().unwrap().query(), "");
    assert_eq!(w.picker().unwrap().len(), 1);
}

#[test]
fn bookmark_and_project_shell_open_in_the_focused_window() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    git_init(&root);
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    fs::write(&a, "alpha\n").unwrap();
    fs::write(&b, "beta\n").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    w.layout_panes(90, 30);
    let left = w.active_pane();
    keys(&mut w, &format!("mm:vsplit {}\n", b.display()));
    let right = w.active_pane();
    assert_ne!(left, right);

    keys(&mut w, "mg");
    let shell = w.active_document_id();
    assert!(w.terminal_input_mode());
    assert_eq!(w.active_pane(), right);
    assert_eq!(w.pane_count(), 2);
    input(&mut w, Input::Control('h'));
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.document.path(), Some(a.as_path()));

    // A shell already visible in the right window still opens here, without
    // moving focus or starting a second job.
    keys(&mut w, "mg");
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.active_document_id(), shell);
    assert_eq!(w.terminal_programs().count(), 1);
    input(&mut w, Input::Control('/'));
    keys(&mut w, "ma");
    assert_eq!(w.document.path(), Some(a.as_path()));
    assert_eq!(w.active_pane(), left);
    input(&mut w, Input::Control('l'));
    assert_eq!(w.active_pane(), right);
    assert_eq!(w.active_document_id(), shell);
    assert_eq!(w.pane_count(), 2);
}

#[test]
fn recent_files_use_visit_order_include_closed_buffers_and_skip_missing_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    let old = root.join("old.txt");
    for path in [&a, &b, &old] {
        fs::write(path, "text").unwrap();
    }
    let mut w = Workspace::open(&a).unwrap();
    w.restore_file_positions(vec![
        SavedFilePosition {
            path: old.clone().into_os_string(),
            line: 0,
            column: 0,
            timestamp: 1,
        },
        SavedFilePosition {
            path: root.join("missing").into_os_string(),
            line: 0,
            column: 0,
            timestamp: 2,
        },
    ]);
    keys(&mut w, &format!("\x1b:e {}\n:bd\nso", b.display()));
    let picker = w.picker().unwrap();
    assert_eq!(picker.title(), "Recent files");
    assert_eq!(picker.len(), 3);
    assert_eq!(picker.label(0), a.to_str());
    assert_eq!(picker.label(1), b.to_str());
    assert_eq!(picker.label(2), old.to_str());
    input(&mut w, Input::Down);
    input(&mut w, Input::Enter);
    assert_eq!(w.document.path(), Some(b.as_path()));
}
