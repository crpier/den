use super::*;
use crate::{
    document::Document,
    editing::Input,
    workspace::{Effect, PiControl, PiEvent, PiRequest, PiUpdate, picker::grep},
};
use std::{fs, process::Command};

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn command(w: &mut Workspace, command: &str) -> Option<Effect> {
    assert!(w.handle(Input::Char(':')).is_none());
    assert!(w.handle(Input::Paste(command.to_owned())).is_none());
    w.handle(Input::Enter)
}

fn picker_rows(w: &mut Workspace, mut effect: Option<Effect>) -> Vec<String> {
    while let Some(next) = effect {
        let Effect::Picker(request) = next else {
            panic!("expected picker work");
        };
        effect = w.finish_picker(request.run());
    }
    let picker = w.picker().unwrap();
    (0..picker.len())
        .map(|row| picker.label(row).unwrap().to_owned())
        .collect()
}

#[test]
fn filesystem_and_search_resume_their_pinned_scope_not_the_replacement_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    let local = nested.join("included.txt");
    fs::write(&local, "unique search phrase\n").unwrap();
    let outside = root.join("outside.txt");
    fs::write(&outside, "unique search phrase\n").unwrap();
    let mut w = Workspace::open(&outside).unwrap();

    for search in [false, true] {
        w.set_project_root(Some(nested.clone()));
        let effect = if search {
            w.start_grep(
                "unique search phrase".into(),
                false,
                grep::Options::default(),
            )
        } else {
            w.start_filesystem_picker()
        };
        let rows = picker_rows(&mut w, effect);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("included.txt"), "{rows:?}");
        assert!(w.handle(Input::Control('c')).is_none());
        w.set_project_root(Some(root.clone()));
        let effect = w.resume_picker();
        assert_eq!(picker_rows(&mut w, effect), rows);
        assert!(w.handle(Input::Control('c')).is_none());
    }
}

#[tokio::test]
async fn comparison_review_and_project_scope_keep_distinct_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    git(&root, &["init", "-q"]);
    let file = root.join("live.txt");
    fs::write(&file, "before\n").unwrap();
    git(&root, &["add", "live.txt"]);
    fs::write(&file, "working edit\n").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    w.layout_panes(100, 25);
    let Some(Effect::GitDiff(request)) = command(&mut w, "gitdiffall") else {
        panic!("expected a Git comparison");
    };
    w.finish_git_diff(request.run().await);
    let facts = w.project_facts();
    let directories = facts.project_stage().unwrap();
    assert_eq!(directories.directory, root);
    assert!(!directories.scoped);

    let foreign = tempfile::tempdir().unwrap();
    let foreign = foreign.path().canonicalize().unwrap();
    git(&foreign, &["init", "-q"]);
    w.set_project_root(Some(foreign.clone()));
    let facts = w.project_facts();
    let roots = facts.exploration_roots();
    assert_eq!(roots.project, Some(foreign.as_path()));
    assert_eq!(roots.review, Some(root.as_path()));
    assert_eq!(facts.git_comparison_start(true), Some(root.as_path()));
    assert!(w.stage_git_project().is_none());
    assert_eq!(
        w.message,
        "Project scope differs from this comparison; check :project before staging"
    );
}

#[test]
fn launch_scope_and_resumed_pi_logical_cwd_stay_independent() {
    let launch = tempfile::tempdir().unwrap();
    let launch = launch.path().canonicalize().unwrap();
    fs::write(launch.join("launch.txt"), "contents").unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    w.layout_panes(100, 25);
    w.launch_directory = Some(launch.clone());

    let effect = w.start_filesystem_picker();
    assert_eq!(picker_rows(&mut w, effect), ["launch.txt"]);
    assert!(w.handle(Input::Control('c')).is_none());
    assert_eq!(w.bookmark_scope(), None);
    git(&launch, &["init", "-q"]);
    assert_eq!(w.bookmark_scope(), Some(launch.clone()));

    let saved = tempfile::tempdir().unwrap();
    let cwd = saved.path().join("worktree/subdir");
    fs::create_dir_all(&cwd).unwrap();
    git(cwd.parent().unwrap(), &["init", "-q"]);
    let session = saved.path().join("session.jsonl");
    let Some(Effect::Pi(PiRequest::Open {
        generation,
        directory,
        session: Some(requested),
    })) = command(&mut w, &format!("pi {}", session.display()))
    else {
        panic!("expected a Pi resume request");
    };
    assert_eq!(directory, launch);
    assert_eq!(Path::new(&requested), session);
    assert_eq!(w.editor_path_base(), None);
    for event in [
        PiEvent::SessionFile(session.clone()),
        PiEvent::SessionWorkingDirectory(cwd.clone()),
        PiEvent::Ready,
    ] {
        w.finish_pi(PiUpdate { generation, event });
    }
    assert_eq!(w.editor_path_base(), Some(cwd.as_path()));
    assert_eq!(
        w.project_facts().pi_project_directory(),
        Some(launch.clone())
    );
    assert_eq!(w.bookmark_scope(), Some(launch));
    assert!(matches!(
        command(&mut w, "pinew"),
        Some(Effect::Pi(PiRequest::Control(PiControl::New)))
    ));
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::FreshSession {
            previous_file: Some(session),
        },
    });
    assert_eq!(w.editor_path_base(), Some(cwd.as_path()));
}

#[test]
fn explorer_is_a_picker_scope_but_not_a_bookmark_or_command_directory() {
    let explorer = Path::new("/explored");
    let pin = Path::new("/pinned");
    let terminal = Path::new("/terminal");
    let launch = Path::new("/launch");
    let mut facts = ProjectFacts {
        pin: None,
        explorer: Some(explorer),
        file: None,
        source: None,
        source_checkout: None,
        comparison: None,
        terminal: Some(terminal),
        launch: Some(launch),
        pi_cwd: None,
    };
    assert!(matches!(facts.picker_scope(), ProjectScope::Explicit(root) if root == explorer));
    assert_eq!(facts.bookmark_scope().as_deref(), Some(terminal));
    assert_eq!(facts.editor_path_base(false), Some(launch));
    assert_eq!(facts.editor_path_base(true), None);
    facts.pin = Some(pin);
    assert!(matches!(facts.picker_scope(), ProjectScope::Explicit(root) if root == pin));
    assert_eq!(facts.bookmark_scope().as_deref(), Some(pin));
    assert_eq!(facts.editor_path_base(false), Some(launch));
}
