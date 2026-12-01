use den::{
    editing::Input,
    workspace::{Effect, SavedFilePosition, SavedJump, Workspace},
};
use std::path::Path;

fn restore(workspace: &mut Workspace, file: &Path, line: usize, column: usize) {
    workspace.restore_file_positions(vec![SavedFilePosition {
        path: file.canonicalize().unwrap().into_os_string(),
        line,
        column,
        timestamp: 0,
    }]);
}

fn open(workspace: &mut Workspace, path: &Path, command: &str) {
    for ch in format!(":{command} {}", path.display()).chars() {
        workspace.handle(Input::Char(ch));
    }
    let Some(Effect::Open(request)) = workspace.handle(Input::Enter) else {
        panic!("expected file open: {}", workspace.message);
    };
    workspace.finish_open(request.read(None));
}

#[test]
fn remembered_position_clamps_after_external_changes_and_uses_whole_graphemes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file.txt");
    std::fs::write(&file, "prefix\r\na👩‍💻z").unwrap();
    let mut workspace = Workspace::open(&file).unwrap();
    restore(&mut workspace, &file, 1, 4); // Inside the emoji after an external edit.
    assert_eq!(workspace.cursor_line(), 1);
    assert_eq!(workspace.view.cursor, "prefix\r\na".len());
    restore(&mut workspace, &file, usize::MAX, usize::MAX);
    assert_eq!(workspace.cursor_line(), 1);
    assert_eq!(workspace.view.cursor, "prefix\r\na👩‍💻".len());
}

#[test]
fn ordinary_split_restores_but_explicit_jump_destination_wins() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.txt");
    let second = dir.path().join("second.txt");
    std::fs::write(&first, "first\n").unwrap();
    std::fs::write(&second, "zero\none\ntwo").unwrap();
    let mut workspace = Workspace::open(&first).unwrap();
    restore(&mut workspace, &second, 2, 1);
    open(&mut workspace, &second, "split");
    assert_eq!(workspace.pane_count(), 2);
    assert_eq!((workspace.cursor_line(), workspace.cursor_column()), (2, 1));

    let mut workspace = Workspace::open(&first).unwrap();
    restore(&mut workspace, &second, 2, 1);
    workspace.restore_jumps(vec![SavedJump {
        path: second.canonicalize().unwrap().into_os_string(),
        line: 1,
        column: 0,
        timestamp: 1,
    }]);
    let Some(Effect::Open(request)) = workspace.handle(Input::Control('o')) else {
        panic!("expected jump to a file not yet open");
    };
    workspace.finish_open(request.read(None));
    assert_eq!((workspace.cursor_line(), workspace.cursor_column()), (1, 0));
}
