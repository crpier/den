use den::{
    editing::{
        Command, Input,
        panes::{PaneCommand, PiCommand},
    },
    workspace::{Effect, ProjectWorkspace, Workspace},
};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

fn keys(workspace: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        let input = match key {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x17' => Input::Control('w'),
            ch => Input::Char(ch),
        };
        if let Some(Effect::Open(request)) = workspace.handle(input) {
            workspace.finish_open(request.read(None));
        }
    }
}

fn file(root: &Path, name: &str) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, "abcde\nfghij\nklmno\npqrst\n").unwrap();
    path
}

fn snapshot(state: &Path) -> PathBuf {
    fs::read_dir(state.join("workspaces"))
        .unwrap()
        .flatten()
        .map(|file| file.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap()
}

#[test]
fn remembers_the_checkout_layout_hidden_files_and_independent_views_not_global_carets() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state = root.join("state");
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("src")).unwrap();
    let a = file(&root, "a.txt");
    let b = file(&root, "b.txt");
    let hidden = file(&root, "hidden.txt");
    let (mut w, store) = ProjectWorkspace::open(&root.join("src"), &state, vec![]);
    w.layout_panes(100, 30);
    keys(
        &mut w,
        &format!(":e {}\n2G:e {}\n", hidden.display(), a.display()),
    );
    keys(&mut w, &format!("2G:vs\n3Gll:sp {}\n", b.display()));
    keys(&mut w, "4G\x17k\x17>");
    let layout: Vec<_> = w
        .layout_panes(100, 30)
        .into_iter()
        .map(|(_, area)| area)
        .collect();
    assert_eq!(layout.len(), 3);
    keys(&mut w, &format!(":tabnew {}\n4Gl", a.display()));
    store.unwrap().save(&w).unwrap();
    let positions = w.take_file_positions();
    let (mut restored, _) = ProjectWorkspace::open(&root, &state, positions);
    assert_eq!(restored.tab_count(), 2);
    assert_eq!(restored.view.cursor, 19);
    let shared = restored.active_document_id();
    keys(&mut restored, "gt");
    assert_eq!(restored.active_document_id(), shared);
    assert_eq!(restored.view.cursor, 14);
    assert_eq!(
        restored
            .layout_panes(100, 30)
            .into_iter()
            .map(|(_, area)| area)
            .collect::<Vec<_>>(),
        layout
    );
    keys(&mut restored, "\x17j");
    assert_eq!(restored.document.path(), Some(b.as_path()));
    assert_eq!(restored.cursor_line(), 3);
    keys(&mut restored, "\x17h");
    assert_eq!(restored.active_document_id(), shared);
    assert_eq!(restored.cursor_line(), 1);
    keys(&mut restored, "[b");
    assert_eq!(restored.document.path(), Some(hidden.as_path()));
    assert_eq!(restored.cursor_line(), 1);
}

#[test]
fn restores_only_disk_files_even_when_the_focused_tab_was_a_tool() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let state = root.join("state");
    let a = file(&project, "saved.txt");
    let outside = file(&root, "outside.txt");
    let (mut w, store) = ProjectWorkspace::open(&project, &state, vec![]);
    keys(&mut w, &format!(":e {}\niSECRET\x1b", a.display()));
    keys(&mut w, &format!(":vs {}\n", outside.display()));
    keys(
        &mut w,
        &format!(":tabnew {}\n", project.join("new").display()),
    );
    keys(&mut w, ":tabnew\niDRAFT\x1b:tabnew\n:term\n");
    assert_eq!(w.terminal_programs().count(), 1);
    store.unwrap().save(&w).unwrap();
    let path = snapshot(&state);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    let json = fs::read_to_string(path).unwrap();
    assert!(!json.contains("SECRET") && !json.contains("DRAFT"));
    let (restored, _) = ProjectWorkspace::open(&project, &state, vec![]);
    assert_eq!(restored.terminal_programs().count(), 0);
    assert_eq!((restored.tab_count(), restored.pane_count()), (1, 1));
    assert_eq!(restored.document.path(), Some(a.as_path()));
    assert_eq!(
        restored.document.snapshot().to_string(),
        fs::read_to_string(a).unwrap()
    );
    assert!(!restored.document.is_dirty());
    assert!(!project.join("new").exists());
    let (other, _) = ProjectWorkspace::open(&root, &state, vec![]);
    assert!(other.document.path().is_none());
}

#[test]
fn a_pi_conversation_reopens_only_the_file_hidden_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state = root.join("state");
    let path = file(&root, "notes.txt");
    let (mut w, store) = ProjectWorkspace::open(&root, &state, vec![]);
    keys(&mut w, &format!(":e {}\n3G", path.display()));
    // Don't dispatch this effect: no agent process is needed to exercise its buffers.
    let open = Command::Pane(PaneCommand::Pi(PiCommand::Open(None)));
    assert!(matches!(w.execute(open), Some(Effect::Pi(_))));
    assert!(w.document.path().is_none());
    store.unwrap().save(&w).unwrap();
    let (mut restored, _) = ProjectWorkspace::open(&root, &state, vec![]);
    assert_eq!(restored.pane_count(), 1);
    assert_eq!(restored.document.path(), Some(path.as_path()));
    assert_eq!(restored.cursor_line(), 2);
    assert!(restored.take_pi_quit_request().is_none());
}

#[test]
fn missing_files_collapse_splits_and_tabs_without_creating_new_buffers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state = root.join("state");
    let a = file(&root, "a.txt");
    let b = file(&root, "missing.txt");
    let (mut w, store) = ProjectWorkspace::open(&root, &state, vec![]);
    keys(
        &mut w,
        &format!(
            ":e {}\n4Gll:vs {}\n:tabnew {}\n",
            a.display(),
            b.display(),
            b.display()
        ),
    );
    store.unwrap().save(&w).unwrap();
    fs::remove_file(&b).unwrap();
    fs::write(&a, "é").unwrap();
    let (restored, _) = ProjectWorkspace::open(&root, &state, vec![]);
    assert_eq!((restored.tab_count(), restored.pane_count()), (1, 1));
    assert_eq!(restored.document.path(), Some(a.as_path()));
    assert_eq!(restored.view.cursor, 0);
    assert!(restored.message.contains("missing.txt"));
    assert!(!b.exists());
    fs::remove_file(&a).unwrap();
    std::os::unix::fs::symlink(file(&root, "replacement"), &a).unwrap();
    let (scratch, _) = ProjectWorkspace::open(&root, &state, vec![]);
    assert!(scratch.document.path().is_none());
    assert!(scratch.message.contains("a.txt"));
}

#[test]
fn stale_writers_and_invalid_snapshots_cannot_replace_the_saved_layout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let state = root.join("state");
    let (mut w, store) = ProjectWorkspace::open(root, &state, vec![]);
    let (other, stale) = ProjectWorkspace::open(root, &state, vec![]);
    keys(&mut w, &format!(":e {}\n", file(root, "file").display()));
    store.unwrap().save(&w).unwrap();
    assert!(stale.unwrap().save(&other).is_err());
    let path = snapshot(&state);
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let file = json["files"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .next()
        .unwrap();
    file["relative"] = serde_json::to_value(std::ffi::OsString::from("../escape")).unwrap();
    fs::write(&path, json.to_string()).unwrap();
    let (scratch, store) = ProjectWorkspace::open(root, &state, vec![]);
    assert!(store.is_none());
    assert!(scratch.message.contains("Cannot restore workspace"));
    assert!(scratch.document.path().is_none());
}
