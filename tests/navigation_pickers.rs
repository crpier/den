use den::{
    editing::Input,
    workspace::{Effect, Workspace},
};
use std::{fs, path::Path, process::Command};

fn input(w: &mut Workspace, input: Input) {
    let mut effect = w.handle(input);
    while let Some(next) = effect {
        effect = match next {
            Effect::Picker(work) => w.finish_picker(work.run()),
            Effect::Open(work) => {
                w.finish_open(work.read(None));
                None
            }
            _ => panic!("unexpected effect"),
        };
    }
}

fn keys(w: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        input(w, Input::Char(key));
    }
}

fn labels(w: &Workspace) -> Vec<&str> {
    let picker = w.picker().unwrap();
    assert!(picker.status().is_none(), "{:?}", picker.status());
    (0..picker.len())
        .map(|i| picker.label(i).unwrap())
        .collect()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn filesystem_picker_lists_hidden_files_and_respects_ignores_outside_git() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    for (name, text) in [
        ("main.txt", "main"),
        (".hidden\nconfig", "hidden"),
        (".gitignore", "ignored.txt\n"),
        (".ignore", "ignored-too.txt\n"),
        ("ignored.txt", "ignored"),
        ("ignored-too.txt", "ignored"),
    ] {
        fs::write(path.join(name), text).unwrap();
    }
    fs::create_dir(path.join(".git")).unwrap();
    fs::write(path.join(".git/metadata"), "metadata").unwrap();
    let mut w = Workspace::open(&path.join("main.txt")).unwrap();
    keys(&mut w, "sF");
    let names = labels(&w);
    assert!(names.contains(&"main.txt"));
    assert!(names.contains(&".hidden\nconfig"));
    assert!(
        !names
            .iter()
            .any(|name| name.starts_with("ignored") || *name == ".git/metadata")
    );
    input(&mut w, Input::Paste("hidden".into()));
    assert_eq!(labels(&w), [".hidden\nconfig"]);
    input(&mut w, Input::Enter);
    assert_eq!(w.document.snapshot().to_string(), "hidden");
}

#[test]
fn git_files_follow_the_checkout_of_a_rendered_markdown_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("note.md"), "# Project notes\n").unwrap();
    fs::write(root.join("other.txt"), "also in this checkout\n").unwrap();
    let mut w = Workspace::open(&root.join("note.md")).unwrap();
    keys(&mut w, " m");
    assert!(
        w.document.path().is_none(),
        "the reader is not a file buffer"
    );
    keys(&mut w, "sf");
    let names = labels(&w);
    assert_eq!(names, ["note.md", "other.txt"]);
}

#[test]
fn changed_files_include_staged_unstaged_and_untracked_without_touching_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    fs::create_dir(root.join("src")).unwrap();
    for name in [
        "src/origin.txt",
        "src/old.txt",
        "src/gone.txt",
        "src/clean.txt",
        "outside.txt",
    ] {
        fs::write(root.join(name), name).unwrap();
    }
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.name=Den",
            "-c",
            "user.email=den@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "seed",
        ],
    );
    git(root, &["mv", "src/old.txt", "src/new\nname.txt"]);
    fs::remove_file(root.join("src/gone.txt")).unwrap();
    fs::write(root.join("src/origin.txt"), "updated").unwrap();
    fs::write(root.join("src/untracked.txt"), "untracked").unwrap();
    fs::write(root.join("outside.txt"), "outside").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let mut w = Workspace::open(&root.join("src/origin.txt")).unwrap();
    keys(&mut w, &format!(":project {}", root.join("src").display()));
    input(&mut w, Input::Enter);
    keys(&mut w, "sgc");
    assert_eq!(
        labels(&w),
        ["gone.txt", "new\nname.txt", "origin.txt", "untracked.txt"]
    );
    input(&mut w, Input::Enter);
    assert!(w.message.contains("Cannot open document"));
    assert!(!root.join("src/gone.txt").exists());
    assert!(
        w.picker().is_some(),
        "failed acceptance keeps the picker open"
    );
    input(&mut w, Input::Paste("name.txt".into()));
    input(&mut w, Input::Control('v'));
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.document.snapshot().to_string(), "src/old.txt");
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
}

#[test]
fn todo_picker_finds_project_tags_and_jumps_use_live_comments_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = root.join("main.rs");
    fs::write(
        &source,
        "const S: &str = \"TODO\";\n// TODO later\n/* XXX and FIXME */\n// TODOING\n",
    )
    .unwrap();
    fs::write(root.join(".hidden.rs"), "// BUG: hidden problem\n").unwrap();
    fs::write(root.join(".gitignore"), "excluded.rs\n").unwrap();
    fs::write(root.join("excluded.rs"), "// TODO: hidden problem\n").unwrap();
    let mut w = Workspace::open(&source).unwrap();
    keys(&mut w, "]t");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 3));
    keys(&mut w, "2]t");
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 11));
    keys(&mut w, "]t");
    assert_eq!((w.cursor_line(), w.cursor_column()), (2, 11));
    input(&mut w, Input::Control('o'));
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 3));
    keys(&mut w, "[t");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 3));

    keys(&mut w, "sto");
    input(&mut w, Input::Paste("hidden problem".into()));
    assert_eq!(labels(&w), [".hidden.rs:1"]);
    input(&mut w, Input::Enter);
    assert_eq!(w.document.path(), Some(root.join(".hidden.rs").as_path()));
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 3));

    keys(&mut w, "ggi");
    input(&mut w, Input::Paste("// NOTE newly typed\n".into()));
    input(&mut w, Input::Escape);
    keys(&mut w, "gg]t");
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 3));
    assert!(w.document.is_dirty());
    keys(&mut w, "sto");
    input(&mut w, Input::Paste("newly typed".into()));
    assert_eq!(labels(&w), [".hidden.rs:1"]);
    input(&mut w, Input::Control('d'));
    assert!(
        labels(&w).is_empty(),
        "disk-only TODOs exclude unsaved edits"
    );
}
