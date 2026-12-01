use super::*;

fn fixture(name: &str) -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, "wrld\r\n").unwrap();
    let workspace = Workspace::open(&path).unwrap();
    (dir, workspace)
}

fn check_reply(workspace: &mut Workspace) -> SpellResponse {
    let SpellRequest(Job::Check {
        document,
        revision,
        generation,
        ..
    }) = workspace
        .next_spell_check()
        .expect("enabled buffer has work")
    else {
        unreachable!()
    };
    SpellResponse(Reply::Checked {
        document,
        revision,
        generation,
        result: Ok(std::iter::once(0..4).collect()),
    })
}

fn keys(workspace: &mut Workspace, keys: &str) -> Option<Effect> {
    keys.chars()
        .fold(None, |_, key| workspace.handle(Input::Char(key)))
}

fn suggestions(workspace: &mut Workspace) -> SpellResponse {
    let Some(Effect::Spell(SpellRequest(Job::Suggest { id, location }))) = keys(workspace, "z=")
    else {
        panic!("z= did not request suggestions")
    };
    SpellResponse(Reply::Suggested {
        id,
        location,
        result: Ok(vec!["world".into(), "World".into()]),
    })
}

#[test]
fn default_prose_is_shared_but_yos_belongs_to_one_window() {
    let (_dir, mut workspace) = fixture("notes.md");
    let first = workspace.active_pane();
    let result = check_reply(&mut workspace);
    workspace.finish_spell(result);
    keys(&mut workspace, ":vsplit");
    workspace.handle(Input::Enter);
    let second = workspace.active_pane();
    assert_ne!(first, second);
    assert!(workspace.spelling_marks(second).is_some());
    keys(&mut workspace, "yos");
    assert!(workspace.spelling_marks(second).is_none());
    assert!(workspace.spelling_marks(first).is_some());
    keys(&mut workspace, "yos");
    assert!(workspace.spelling_marks(second).is_some());
    keys(&mut workspace, "[os[os");
    assert!(workspace.spelling_marks(second).is_none());
    assert!(workspace.spelling_marks(first).is_some());
    keys(&mut workspace, "]os]os");
    assert!(workspace.spelling_marks(second).is_some());
    let usage = workspace.take_usage_delta();
    assert_eq!(usage.get("Normal yos"), Some(&2));
    assert_eq!(usage.get("Normal [os"), Some(&2));
    assert_eq!(usage.get("Normal ]os"), Some(&2));

    let (_dir, mut commit) = fixture("COMMIT_EDITMSG");
    assert!(commit.next_spell_check().is_some());
    let (_dir, mut source) = fixture("source.rs");
    assert!(source.next_spell_check().is_none());
    keys(&mut source, "yos");
    assert!(source.next_spell_check().is_some());
}

#[test]
fn suggestions_ignore_intervening_input_and_accept_with_one_undo() {
    let (_dir, mut workspace) = fixture("notes.md");
    let checked = check_reply(&mut workspace);
    workspace.finish_spell(checked);
    let canceled = suggestions(&mut workspace);
    keys(&mut workspace, "lh");
    workspace.finish_spell(canceled);
    assert!(workspace.spell_menu().is_none());
    let current = suggestions(&mut workspace);
    workspace.finish_spell(current);
    workspace.handle(Input::Down);
    workspace.handle(Input::Enter);
    assert_eq!(workspace.document.snapshot().to_string(), "World\r\n");
    assert!(workspace.spelling_marks(workspace.active_pane()).is_none());
    keys(&mut workspace, "u");
    assert_eq!(workspace.document.snapshot().to_string(), "wrld\r\n");
}

#[tokio::test]
async fn personal_dictionary_invalidates_old_results_without_editing_text() {
    let (dir, mut workspace) = fixture("notes.md");
    let current = check_reply(&mut workspace);
    let stale = check_reply(&mut workspace);
    workspace.finish_spell(current);
    let Some(Effect::Spell(request)) = keys(&mut workspace, "zg") else {
        panic!("zg did not add a word")
    };
    let directory = dir.path().join("spell");
    workspace.finish_spell(request.run(Some(directory.clone())).await);
    workspace.finish_spell(stale);
    assert!(workspace.spelling_marks(workspace.active_pane()).is_none());
    assert!(!workspace.document.is_dirty());
    assert!(dictionary::load(&directory).unwrap().contains("wrld"));
    let request = workspace.next_spell_check().unwrap();
    workspace.finish_spell(request.run(Some(directory)).await);
    assert!(
        workspace
            .spelling_marks(workspace.active_pane())
            .unwrap()
            .is_empty()
    );
}
