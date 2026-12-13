use std::fs;

use super::*;
use crate::{
    document::{
        Document, Transaction,
        rendered_markdown::{PiFragment, PiSection, PiToolDetail, render_pi_transcript},
    },
    editing::Input,
};

fn follow(workspace: &mut Workspace, key: char) -> bool {
    assert!(workspace.handle(Input::Char('g')).is_none());
    let Some(Effect::Open(request)) = workspace.handle(Input::Char(key)) else {
        return false;
    };
    let opened = request.read(None);
    let ok = opened.is_ok();
    workspace.finish_open(opened);
    ok
}

fn show_pi(workspace: &mut Workspace, cwd: &Path, rows: Vec<PiSection<'_>>) {
    let document = render_pi_transcript(rows, 0).unwrap();
    let id = workspace.register_open_document(document, false).0;
    workspace.pi.transcript = Some(id);
    workspace.pi.directory = Some(cwd.to_owned());
    workspace.pi.state = super::super::State::Idle;
    assert!(workspace.show_pi_transcript());
    workspace.layout_panes(48, 12);
}

fn body(markdown: &str) -> PiSection<'_> {
    PiSection {
        fragments: vec![PiFragment::Markdown(markdown)],
        ..PiSection::default()
    }
}

#[test]
fn gf_uses_pi_checkout_and_preserves_a_dirty_markdown_file_and_reader_position() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    fs::create_dir(root.join("docs")).unwrap();
    let file = root.join("docs/my file.md");
    fs::write(&file, "first\nsecond\nthird\n").unwrap();
    let mut document = Document::open(&file).unwrap();
    document
        .apply(Transaction::replace(0..5, "dirty"), 0, 0)
        .unwrap();
    let mut workspace = Workspace::new(document);
    let working = workspace.active_document_id();
    show_pi(
        &mut workspace,
        root,
        vec![body("read `docs/my file.md:2:3` here")],
    );
    let pi = workspace.active_document_id();
    let cursor = workspace
        .document
        .snapshot()
        .to_string()
        .find("my file")
        .unwrap();
    workspace.land_at(cursor);
    assert!(follow(&mut workspace, 'F'));
    assert_eq!(workspace.active_document_id(), working);
    assert!(workspace.document.is_dirty());
    assert_eq!(workspace.document.line(0), "dirty");
    assert_eq!((workspace.cursor_line(), workspace.cursor_column()), (1, 2));
    assert!(workspace.focus_buffer_window(pi));
    assert_eq!(workspace.view.cursor, cursor);
}

#[test]
fn markdown_link_opens_editable_working_file_and_missing_file_does_not_replace_pi() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    let file = root.join("my file.md");
    fs::write(&file, "one\ntwo\n").unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    show_pi(
        &mut workspace,
        root,
        vec![body("[destination](my%20file.md#L2) and `./missing.rs`")],
    );
    let pi = workspace.active_document_id();
    assert!(follow(&mut workspace, 'F'));
    assert_eq!(workspace.document.path(), Some(file.as_path()));
    assert!(workspace.document.read_only_reason().is_none());
    assert_eq!(workspace.cursor_line(), 1);
    assert!(workspace.focus_buffer_window(pi));
    let missing = workspace
        .document
        .snapshot()
        .to_string()
        .find("./missing")
        .unwrap();
    workspace.land_at(missing);
    assert!(!follow(&mut workspace, 'f'));
    assert_eq!(workspace.active_document_id(), pi);
    assert_eq!(workspace.view.cursor, missing);
    assert!(
        workspace.message.contains("Cannot open"),
        "{}",
        workspace.message
    );
    assert!(!root.join("missing.rs").exists());
}

#[test]
fn tool_header_follows_exact_argument_not_result_text_or_truncated_label() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    let file = root.join("with spaces.rs");
    let result_file = root.join("printed.rs");
    fs::write(&file, "working source\n").unwrap();
    fs::write(&result_file, "different source\n").unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    let mut tool = PiSection {
        block: Some(PiBlock::Tool {
            key: 1,
            turn: 1,
            foldable: true,
        }),
        detail: Some(PiToolDetail {
            path: Some("with spaces.rs".into()),
            result: None,
            diff: None,
        }),
        ..PiSection::default()
    };
    tool.line("▾ Read with spa… · finished", PiTone::Tool);
    tool.fragments.push(PiFragment::Literal(
        "printed.rs:1".into(),
        None,
        PiTone::Plain,
    ));
    show_pi(&mut workspace, root, vec![tool]);
    let pi = workspace.active_document_id();
    assert!(follow(&mut workspace, 'f'));
    assert_eq!(workspace.document.path(), Some(file.as_path()));
    assert!(workspace.focus_buffer_window(pi));
    workspace.land_at(workspace.document.line_start(1));
    assert!(follow(&mut workspace, 'F'));
    assert_eq!(workspace.document.path(), Some(result_file.as_path()));
}

#[test]
fn a_cross_checkout_resume_uses_the_cached_native_cwd_for_file_jumps() {
    use crate::workspace::{PiEvent, PiUpdate};

    let launch = tempfile::tempdir().unwrap();
    let checkout = tempfile::tempdir().unwrap();
    let storage = tempfile::tempdir().unwrap();
    let path = checkout.path().join("main.rs");
    fs::write(&path, "native checkout\n").unwrap();
    fs::write(launch.path().join("main.rs"), "wrong checkout\n").unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    show_pi(&mut workspace, launch.path(), vec![body("`main.rs`")]);
    // The JSONL can be outside either checkout and need not be reread on gf.
    for event in [
        PiEvent::SessionWorkingDirectory(checkout.path().to_owned()),
        PiEvent::SessionFile(storage.path().join("saved.jsonl")),
    ] {
        workspace.finish_pi(PiUpdate {
            generation: workspace.pi.generation,
            event,
        });
    }
    assert!(follow(&mut workspace, 'f'));
    assert_eq!(workspace.document.path(), Some(path.as_path()));
}

#[test]
fn relative_transcript_paths_do_not_escape_an_unavailable_working_directory() {
    let launch = tempfile::tempdir().unwrap();
    let target = launch.path().join("main.rs");
    fs::write(&target, "wrong checkout\n").unwrap();
    let mut workspace = Workspace::new(Document::from_text(""));
    show_pi(
        &mut workspace,
        &launch.path().join("missing"),
        vec![body("[destination](../main.rs)")],
    );
    let reader = workspace.active_document_id();
    assert!(!follow(&mut workspace, 'f'));
    assert_eq!(workspace.active_document_id(), reader);
    assert!(
        workspace
            .message
            .contains("Pi working directory is unavailable")
    );
}
