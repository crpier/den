use den::{
    editing::{Input, Mode},
    workspace::{Effect, Workspace},
};
use std::fs;

fn keys(workspace: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        let mut effect = workspace.handle(Input::Char(key));
        while let Some(next) = effect {
            effect = match next {
                Effect::Picker(request) => workspace.finish_picker(request.run()),
                _ => panic!("unexpected effect"),
            };
        }
    }
}

#[test]
fn counted_blank_lines_preserve_crlf_and_repeat_as_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.txt");
    fs::write(&path, "indented\r\nnext").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    keys(&mut workspace, "2] ");
    assert_eq!(
        workspace.document.snapshot().to_string(),
        "indented\r\n\r\n\r\nnext"
    );
    assert_eq!(workspace.cursor_line(), 1);
    assert_eq!(workspace.modal.mode(), Mode::Normal);
    keys(&mut workspace, "j3.");
    assert_eq!(workspace.document.line_count(), 7);
    keys(&mut workspace, "uu[ ");
    assert_eq!(
        workspace.document.snapshot().to_string(),
        "\r\nindented\r\nnext"
    );
    assert_eq!(workspace.cursor_line(), 0);
}

#[test]
fn copypath_is_silent_preserves_registers_and_uses_the_buffer_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file with spaces.txt");
    fs::write(&path, "text\n").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    keys(&mut workspace, "yy:copypath");
    let Some(Effect::Clipboard { copy: Some(copied) }) = workspace.handle(Input::Enter) else {
        panic!("expected a clipboard copy");
    };
    assert_eq!(copied, path.canonicalize().unwrap().to_str().unwrap());
    workspace.finish_clipboard(Ok(None));
    assert!(workspace.message.is_empty());
    assert_eq!(workspace.registers.get(None).unwrap().text(), "text\n");
}

#[test]
fn keymaps_distinguishes_copy_path_from_clipboard_find() {
    let mut workspace = Workspace::new(den::document::Document::from_text("some text"));
    keys(&mut workspace, "sk");
    let picker = workspace.picker().unwrap();
    let mappings: Vec<_> = (0..picker.len())
        .filter_map(|row| picker.keymap(row))
        .collect();
    assert!(mappings.iter().any(|row| row.mapping == ":copypath"));
    assert!(mappings.iter().any(|row| row.mapping == "Space yf{char}"));
    assert!(!mappings.iter().any(|row| row.mapping == "Space yf"));
}

#[test]
fn rust_parameter_objects_select_nested_arguments_and_handle_separators() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.rs");
    let text = "fn run(a: i32, b: i32) { outer(a, inner(1, 2), b); }\n";
    fs::write(&path, text).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    keys(&mut workspace, "f1daa");
    assert_eq!(
        workspace.document.snapshot().to_string(),
        text.replace("1, 2", "2")
    );
    keys(&mut workspace, "u0fbdia");
    assert_eq!(
        workspace.document.snapshot().to_string(),
        text.replace("b: i32", "")
    );
    keys(&mut workspace, "u0f1f2daa");
    assert_eq!(
        workspace.document.snapshot().to_string(),
        text.replace(", 2", "")
    );
}

#[test]
fn keybinding_picker_distinguishes_arrows_from_display_row_keys() {
    let mut workspace = Workspace::new(den::document::Document::from_text("some text"));
    keys(&mut workspace, "sk");
    let picker = workspace.picker().unwrap();
    assert!((0..picker.len()).any(|row| picker.label(row) == Some("j")));
    assert!((0..picker.len()).any(|row| picker.label(row) == Some("Down Arrow")));
    keys(&mut workspace, "Up Arrow");
    let picker = workspace.picker().unwrap();
    assert!((0..picker.len()).any(|row| {
        picker.keymap(row).is_some_and(|keymap| {
            keymap.mode == "nv" && keymap.mapping == "Up Arrow" && keymap.alias.is_empty()
        })
    }));
}
