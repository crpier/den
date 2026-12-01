use den::{
    document::Document,
    editing::Input,
    workspace::{Effect, Workspace},
};
use std::{fs, path::Path};

fn keys(w: &mut Workspace, text: &str) {
    for ch in text.chars() {
        let input = match ch {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            ch => Input::Char(ch),
        };
        finish(w, input);
    }
}

fn finish(w: &mut Workspace, input: Input) {
    match w.handle(input) {
        None => {}
        Some(Effect::Open(open)) => w.finish_open(open.read(None)),
        Some(_) => panic!("unexpected effect"),
    }
}

fn edit(w: &mut Workspace, path: &Path) {
    keys(w, &format!(":e {}\n", path.display()));
}

#[test]
fn jumps_go_across_files_and_track_edits_to_the_origin() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "zero\n  λambda\nlast\n").unwrap();
    fs::write(&b, "other file\nnext\n").unwrap();
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "j3l");
    let origin = w.view.cursor;
    edit(&mut w, &b);
    keys(&mut w, "jl");
    let destination = w.view.cursor;
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.document.path().unwrap(), a.canonicalize().unwrap());
    assert_eq!(w.view.cursor, origin);
    keys(&mut w, "I+\x1b");
    finish(&mut w, Input::Control('i'));
    assert_eq!(w.document.path().unwrap(), b.canonicalize().unwrap());
    assert_eq!(w.view.cursor, destination);
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.view.cursor, origin + 1);
    assert!(w.document.is_dirty());
}

#[test]
fn nearby_back_retraces_runs_without_additional_jump_stops() {
    let mut w = Workspace::new(Document::from_text(&"abcdef\n".repeat(25)));
    keys(&mut w, "4Gjjjl");
    assert_eq!((w.cursor_line(), w.cursor_column()), (6, 1));
    keys(&mut w, ":nearback\n");
    assert_eq!((w.cursor_line(), w.cursor_column()), (6, 0));
    keys(&mut w, ":nearback\n");
    assert_eq!((w.cursor_line(), w.cursor_column()), (3, 0));
    keys(&mut w, ":nearback\n");
    assert!(w.message.contains("No earlier nearby"));
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.cursor_line(), 0);
    finish(&mut w, Input::Control('i'));
    assert_eq!(w.cursor_line(), 3);
}

#[test]
fn paragraph_motions_are_nearby_movement_not_deliberate_jumps() {
    let mut w = Workspace::new(Document::from_text("first\n\nsecond\n\nthird\n\nfourth"));
    keys(&mut w, "3G}");
    assert_eq!(w.cursor_line(), 3);
    keys(&mut w, ":nearback\n");
    assert_eq!(w.cursor_line(), 2);
    keys(&mut w, "}{}");
    assert_eq!(w.cursor_line(), 3);
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.cursor_line(), 0);
    finish(&mut w, Input::Control('i'));
    assert_eq!(w.cursor_line(), 3);
}

#[test]
fn split_inherits_a_copy_and_counted_jumps_stay_in_the_focused_pane() {
    let mut w = Workspace::new(Document::from_text(&"line\n".repeat(25)));
    let first_pane = w.active_pane();
    keys(&mut w, "4G8G:split\n17G2");
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.cursor_line(), 3);
    finish(&mut w, Input::Control('i'));
    assert_eq!(w.cursor_line(), 7);
    assert_eq!(
        w.pane_content(first_pane).unwrap().1.cursor,
        7 * "line\n".len()
    );
    finish(&mut w, Input::Control('k'));
    assert_eq!(w.active_pane(), first_pane);
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.cursor_line(), 3);
    finish(&mut w, Input::Control('i'));
    assert_eq!(w.cursor_line(), 7);
}

#[test]
fn restored_jumps_open_unloaded_files_and_missing_files_do_not_trap_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    let c = dir.path().join("c.txt");
    for path in [&a, &b, &c] {
        fs::write(path, "one\n  two\nthree\n").unwrap();
    }
    let mut w = Workspace::open(&a).unwrap();
    keys(&mut w, "j2l");
    edit(&mut w, &b);
    edit(&mut w, &c);
    let persisted = w.persisted_jumps();
    drop(w);
    fs::remove_file(&b).unwrap();
    let mut w = Workspace::open(&c).unwrap();
    w.restore_jumps(persisted);
    finish(&mut w, Input::Control('o'));
    assert!(w.message.contains("Cannot visit jump"));
    finish(&mut w, Input::Control('o'));
    assert_eq!(w.document.path().unwrap(), a.canonicalize().unwrap());
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
    finish(&mut w, Input::Control('i'));
    assert_eq!(w.document.path().unwrap(), c.canonicalize().unwrap());
}
