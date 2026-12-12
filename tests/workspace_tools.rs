use den::{
    document::Document,
    editing::{Input, Mode},
    workspace::{Effect, ShellOutput, ShellScreen, ShellState, TerminalProgram, Workspace},
};
use std::{fs, path::Path, process::Command, sync::Arc};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim_end().into()
}

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for c in text.chars() {
        effect = w.handle(Input::Char(c));
    }
    effect
}

fn settle(w: &mut Workspace, mut effect: Option<Effect>) {
    while let Some(Effect::Picker(request)) = effect {
        effect = w.finish_picker(request.run());
    }
    assert!(effect.is_none());
}

fn choose_topic(w: &mut Workspace) -> Option<Effect> {
    let effect = keys(w, "sgb");
    settle(w, effect);
    let effect = keys(w, "topic");
    settle(w, effect);
    assert_eq!(w.picker().unwrap().len(), 1);
    w.handle(Input::Enter)
}

#[test]
fn local_branch_switch_refuses_dirty_buffer_dirty_disk_and_ignored_collision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-qb", "main"]);
    let file = root.join("main.txt");
    let collision = root.join("private.txt");
    fs::write(&file, "main\n").unwrap();
    fs::write(root.join(".gitignore"), "private.txt\n").unwrap();
    git(root, &["add", "."]);
    let commit = |message| {
        git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                message,
            ],
        )
    };
    commit("main");
    git(root, &["switch", "-qc", "topic"]);
    fs::write(&file, "topic\n").unwrap();
    fs::write(&collision, "committed\n").unwrap();
    git(root, &["add", "-f", "private.txt", "main.txt"]);
    commit("topic");
    git(root, &["switch", "-q", "main"]);
    git(
        root,
        &["update-ref", "refs/remotes/origin/topic-remote", "HEAD"],
    );
    let mut w = Workspace::open(&file).unwrap();
    assert!(keys(&mut w, "ix").is_none());
    w.handle(Input::Escape);
    assert!(choose_topic(&mut w).is_none());
    assert!(w.message.contains("unsaved"));
    assert!(w.picker().is_some());
    w.handle(Input::Control('c'));
    keys(&mut w, "u");

    let mut attempt = || {
        let Some(Effect::SwitchBranch(request)) = choose_topic(&mut w) else {
            panic!("expected branch switch: {}", w.message)
        };
        assert!(w.handle(Input::Char('x')).is_none());
        let result = request.run();
        let ok = result.is_ok();
        w.finish_branch_switch(result);
        ok
    };
    fs::write(&file, "modified outside Den\n").unwrap();
    assert!(!attempt());
    fs::write(&file, "main\n").unwrap();
    fs::write(root.join("untracked"), "new\n").unwrap();
    assert!(!attempt());
    fs::remove_file(root.join("untracked")).unwrap();
    fs::write(&collision, "ignored local content\n").unwrap();
    assert!(!attempt());
    assert_eq!(
        fs::read_to_string(&collision).unwrap(),
        "ignored local content\n"
    );
    assert_eq!(git(root, &["branch", "--show-current"]), "main");
    fs::remove_file(&collision).unwrap();
    assert!(attempt(), "{}", w.message);
    assert_eq!(git(root, &["branch", "--show-current"]), "topic");
    assert_eq!(fs::read_to_string(file).unwrap(), "topic\n");
    assert_eq!(w.document.snapshot().to_string(), "main\n");
}

#[test]
fn quit_from_terminal_input_keeps_shell_text_and_protects_dirty_buffers() {
    let quit = |w: &mut Workspace| {
        assert!(w.terminal_input_mode());
        assert!(w.handle(Input::Control('\\')).is_none());
        assert!(!w.should_quit);
        assert!(w.handle(Input::Control('q')).is_none());
        assert!(!w.terminal_input_mode());
    };
    let mut clean = Workspace::new(Document::from_text(""));
    keys(&mut clean, ":term");
    clean.handle(Input::Enter);
    for input in [
        Input::Char(':'),
        Input::Char('q'),
        Input::Char('a'),
        Input::Enter,
    ] {
        assert!(
            matches!(clean.handle(input.clone()), Some(Effect::Terminal { keys, .. }) if keys == [input])
        );
    }
    assert!(clean.handle(Input::Control('\\')).is_none());
    assert!(
        matches!(clean.handle(Input::Control('\\')), Some(Effect::Terminal { keys, .. }) if keys == [Input::Control('\\')])
    );
    assert!(clean.handle(Input::Control('\\')).is_none());
    assert!(clean.handle(Input::Control('/')).is_none());
    keys(&mut clean, "i");
    assert!(
        matches!(clean.handle(Input::Control('q')), Some(Effect::Terminal { keys, .. }) if keys == [Input::Control('q')])
    );
    quit(&mut clean);
    assert!(clean.should_quit);

    let mut dirty = Workspace::new(Document::from_text(""));
    keys(&mut dirty, "iunsaved");
    dirty.handle(Input::Escape);
    keys(&mut dirty, ":term");
    dirty.handle(Input::Enter);
    quit(&mut dirty);
    assert!(!dirty.should_quit);
    assert!(dirty.confirming_buffer_close());
}

#[test]
fn terminal_buffers_stay_live_read_only_and_preserve_visual_selection() {
    let mut w = Workspace::new(Document::from_text("editor\n"));
    let editor = w.active_document_id();
    let window = w.active_pane();
    keys(&mut w, ":term");
    w.handle(Input::Enter);
    let id = w.active_document_id();
    assert_ne!(id, editor);
    assert_eq!(w.active_pane(), window);
    assert_eq!(w.pane_count(), 1);
    assert!(w.terminal_input_mode());
    let snapshot = |first_row, text: &str| {
        Arc::new(ShellOutput {
            epoch: 1,
            first_row,
            text: text.into(),
        })
    };
    w.set_terminal_output(id, snapshot(0, "old row\nneedle first\nshell prompt"));
    assert!(w.handle(Input::Control('/')).is_none());
    assert!(keys(&mut w, "gg0jviw").is_none());
    assert!(matches!(w.modal.mode(), Mode::Visual(_)));
    // Evict an earlier line while adding more output. The selected word stays put.
    w.set_terminal_output(id, snapshot(1, "needle first\nshell prompt\nnew output"));
    assert!(keys(&mut w, "y").is_none());
    assert_eq!(w.registers.get(None).unwrap().text(), "needle");
    assert_eq!(w.cursor_line(), 0);
    assert!(keys(&mut w, "ddpxo").is_none());
    assert!(!w.terminal_input_mode());
    assert_eq!(
        w.document.snapshot().to_string(),
        "needle first\nshell prompt\nnew output"
    );
    keys(&mut w, ":w");
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.message.contains("read-only"));
    keys(&mut w, "i");
    assert!(
        matches!(keys(&mut w, "x"), Some(Effect::Terminal { document, keys }) if document == id && keys == [Input::Char('x')])
    );
    w.handle(Input::Control('\\'));
    w.handle(Input::Control('n'));
    assert!(!w.terminal_input_mode());
    keys(&mut w, ":term");
    w.handle(Input::Enter);
    assert_ne!(w.active_document_id(), id);
    assert_eq!(w.terminal_programs().count(), 2);
    w.handle(Input::Control('/'));
    keys(&mut w, ":bd");
    w.handle(Input::Enter);
    assert_eq!(w.active_document_id(), id);
    assert_eq!(w.terminal_programs().count(), 1);
    keys(&mut w, ":bd");
    w.handle(Input::Enter);
    assert_eq!(w.active_document_id(), editor);
    assert_eq!(w.document.snapshot().to_string(), "editor\n");
}

#[test]
fn bottom_shell_toggles_from_any_window_without_unloading_its_buffer() {
    let mut w = Workspace::new(Document::from_text("editor\n"));
    w.layout_panes(100, 30);
    let left = w.active_pane();
    keys(&mut w, ":vsplit");
    w.handle(Input::Enter);
    let right = w.active_pane();
    w.handle(Input::Control('w'));
    keys(&mut w, "12>");
    let before = w.layout_panes(100, 30);
    assert_eq!(before.len(), 2);
    assert!(before[1].1.width > 55);

    w.handle(Input::Control('/'));
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.terminal_input_mode());
    assert_eq!(
        w.message,
        format!(
            "Shell starts in {}",
            std::env::current_dir().unwrap().display()
        )
    );
    let shell = w.active_document_id();
    let bottom = w.active_pane();
    let shown = w.layout_panes(100, 30);
    let area = shown.iter().find(|(id, _)| *id == bottom).unwrap().1;
    assert_eq!((area.x, area.width, area.y + area.height), (0, 100, 30));
    assert_eq!(shown.len(), 3);
    w.handle(Input::Control('/'));
    assert!(!w.terminal_input_mode());
    assert_eq!(w.active_pane(), right);
    assert_eq!(w.layout_panes(100, 30), before);
    assert_eq!(w.terminal_programs().next().unwrap().0, shell);

    w.handle(Input::Control('_'));
    let bottom = w.active_pane();
    assert_eq!(w.active_document_id(), shell);
    assert!(w.terminal_input_mode());
    w.handle(Input::Control('\\'));
    w.handle(Input::Control('n'));
    assert!(!w.terminal_input_mode());
    assert_eq!(w.active_pane(), bottom);
    assert_eq!(w.pane_count(), 3);
    w.handle(Input::Control('k'));
    if w.active_pane() != left {
        w.handle(Input::Control('h'));
    }
    assert_eq!(w.active_pane(), left);
    w.handle(Input::Control('/'));
    assert_eq!(w.active_pane(), left);
    assert_eq!(w.layout_panes(100, 30), before);

    w.handle(Input::Control('/'));
    assert_eq!(w.active_document_id(), shell);
    assert_eq!(w.terminal_programs().count(), 1);
    assert!(w.terminal_input_mode());
    w.handle(Input::Control('\\'));
    w.handle(Input::Control('n'));
    keys(&mut w, ":only");
    w.handle(Input::Enter);
    w.handle(Input::Control('/'));
    assert_eq!(w.pane_count(), 1);
    assert_ne!(w.active_document_id(), shell);
    assert_eq!(w.terminal_programs().next().unwrap().0, shell);
}

#[test]
fn entering_an_existing_live_terminal_window_resumes_input() {
    let mut w = Workspace::new(Document::from_text("editor\n"));
    w.layout_panes(90, 30);
    let source = w.active_pane();
    w.handle(Input::Control('/'));
    let shell = w.active_document_id();
    let bottom = w.active_pane();
    assert!(w.terminal_input_mode());
    w.handle(Input::Control('k'));
    assert_eq!(w.active_pane(), source);
    w.handle(Input::Control('j'));
    assert_eq!(w.active_pane(), bottom);
    assert!(w.terminal_input_mode());
    w.handle(Input::Control('\\'));
    w.handle(Input::Control('n'));
    w.handle(Input::Control('j'));
    assert!(!w.terminal_input_mode()); // A failed move does not refocus the window.

    w.handle(Input::Control('k'));
    w.handle(Input::Control('w'));
    keys(&mut w, "p");
    assert!(w.terminal_input_mode());
    w.handle(Input::Control('k'));
    w.set_terminal_screen(
        shell,
        Arc::new(ShellScreen {
            status: Some("Terminal failed".into()),
            state: ShellState::Failed,
            ..ShellScreen::default()
        }),
    );
    w.handle(Input::Control('j'));
    assert_eq!(w.active_pane(), bottom);
    assert!(!w.terminal_input_mode());
}

#[test]
fn hidden_job_remains_available_and_failure_is_inspectable_until_restart_or_stop() {
    let mut w = Workspace::new(Document::from_text("editor"));
    let editor = w.active_document_id();
    keys(&mut w, ":term");
    w.handle(Input::Enter);
    let shell = w.active_document_id();
    w.set_terminal_screen(shell, Arc::new(ShellScreen::default()));
    w.handle(Input::Control('/'));
    keys(&mut w, ":restart");
    w.handle(Input::Enter);
    assert!(w.message.contains("still running"));
    keys(&mut w, ":hide");
    w.handle(Input::Enter);
    assert_eq!(w.active_document_id(), editor);
    let effect = keys(&mut w, "s ");
    settle(&mut w, effect);
    let picker = w.picker().unwrap();
    assert!((0..picker.len()).any(|row| picker.label(row).unwrap().contains("hidden · running")));
    w.handle(Input::Control('c'));
    w.set_terminal_output(
        shell,
        Arc::new(ShellOutput {
            epoch: 1,
            first_row: 0,
            text: "failure details".into(),
        }),
    );
    w.set_terminal_screen(
        shell,
        Arc::new(ShellScreen {
            state: ShellState::Failed,
            status: Some("Exited with code 7 · :restart".into()),
            ..ShellScreen::default()
        }),
    );
    w.handle(Input::Control('6'));
    assert_eq!(w.active_document_id(), shell);
    assert!(!w.terminal_input_mode());
    assert_eq!(w.document.snapshot().to_string(), "failure details");
    keys(&mut w, ":restart");
    w.handle(Input::Enter);
    assert!(w.terminal_input_mode());
    assert!(w.terminal_needs_start(shell));
    assert_eq!(w.document.snapshot().to_string(), "");
    w.handle(Input::Control('/'));
    keys(&mut w, ":stop");
    w.handle(Input::Enter);
    assert_eq!(w.active_document_id(), editor);
    assert_eq!(w.terminal_programs().count(), 0);
}

#[test]
fn shell_exit_uses_a_fresh_scratch_after_retiring_the_startup_placeholder() {
    let project = tempfile::tempdir().unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    let scratch = w.active_document_id();
    let window = w.active_pane();
    keys(&mut w, ":");
    let _ = w.handle(Input::Paste(format!(
        "project {}",
        project.path().display()
    )));
    let _ = w.handle(Input::Enter);
    keys(&mut w, "mg");
    let shell = w.active_document_id();
    assert_ne!(shell, scratch);
    assert!(w.terminal_input_mode());
    w.handle(Input::Control('/'));
    keys(&mut w, "[b]b");
    w.handle(Input::Control('6'));
    assert_eq!(w.active_document_id(), shell);
    keys(&mut w, "i");
    assert!(w.terminal_input_mode());

    w.set_terminal_screen(shell, exited_shell());
    let replacement = w.active_document_id();
    assert_ne!(replacement, scratch);
    assert_ne!(replacement, shell);
    assert_eq!(w.active_pane(), window);
    assert!(w.document.is_empty());
    assert!(!w.terminal_input_mode());
    assert!(w.terminal_programs().next().is_none());
    keys(&mut w, "[b]b");
    w.handle(Input::Control('6'));
    assert_eq!(w.active_document_id(), replacement);

    keys(&mut w, "mg");
    assert_ne!(w.active_document_id(), shell);
    assert!(w.terminal_input_mode());
}

#[test]
fn background_shell_exit_closes_its_buffer_in_every_tab_without_stealing_focus() {
    let project = tempfile::tempdir().unwrap();
    let mut w = Workspace::new(Document::from_text("source"));
    let source = w.active_document_id();
    keys(&mut w, ":");
    w.handle(Input::Paste(format!(
        "project {}",
        project.path().display()
    )));
    w.handle(Input::Enter);
    keys(&mut w, "mg");
    let shell = w.active_document_id();
    w.handle(Input::Control('/'));
    keys(&mut w, ":tabnew");
    w.handle(Input::Enter);
    let scratch = w.active_document_id();
    keys(&mut w, "mg");
    assert_eq!(w.active_document_id(), shell);
    w.handle(Input::Control('/'));
    keys(&mut w, ":tabnew");
    w.handle(Input::Enter);
    let origin = w.active_pane();
    keys(&mut w, "iunsaved");
    assert_eq!(w.modal.mode(), Mode::Insert);

    w.set_terminal_screen(shell, exited_shell());
    assert_eq!(w.active_pane(), origin);
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert_eq!(w.document.snapshot().to_string(), "unsaved");
    assert!(w.terminal_programs().next().is_none());
    w.handle(Input::Escape);
    keys(&mut w, "gT");
    assert_eq!(w.active_document_id(), scratch);
    keys(&mut w, "[b");
    assert_eq!(w.active_document_id(), scratch);
    keys(&mut w, "gT[b");
    assert_eq!(w.active_document_id(), source);
}

fn exited_shell() -> Arc<ShellScreen> {
    Arc::new(ShellScreen {
        state: ShellState::Exited,
        ..ShellScreen::default()
    })
}

#[test]
fn lazygit_opens_fresh_buffers_separate_from_the_project_shell() {
    let project = tempfile::tempdir().unwrap();
    git(project.path(), &["init", "-q"]);
    let file = project.path().join("test.txt");
    fs::write(&file, "test\n").unwrap();
    let mut w = Workspace::open(&file).unwrap();
    let origin = w.active_pane();
    keys(&mut w, "mg");
    assert_eq!(
        w.terminal_programs().next().unwrap().1,
        &TerminalProgram::Project(project.path().into())
    );
    assert_eq!(w.pane_count(), 1);
    w.handle(Input::Control('/'));
    keys(&mut w, " lg");
    let lazygit_id = w.active_document_id();
    assert_eq!(
        w.terminal_programs()
            .find(|(id, _)| *id == lazygit_id)
            .unwrap()
            .1,
        &TerminalProgram::LazyGit(project.path().into())
    );
    assert_eq!(w.active_pane(), origin);
    assert_eq!(w.pane_count(), 1);
    w.handle(Input::Control('/'));
    keys(&mut w, " lg");
    assert_ne!(w.active_document_id(), lazygit_id);
    assert_eq!(w.terminal_programs().count(), 3);
}
