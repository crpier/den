use den::{
    editing::{Input, Mode},
    workspace::Workspace,
};

fn rust(source: &str) -> Workspace {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.rs");
    std::fs::write(&path, source).unwrap();
    Workspace::open(&path).unwrap()
}

fn keys(workspace: &mut Workspace, text: &str) {
    for key in text.chars() {
        workspace.handle(if key == '\u{1b}' {
            Input::Escape
        } else {
            Input::Char(key)
        });
    }
}

fn text(workspace: &Workspace) -> String {
    workspace.document.snapshot().to_string()
}

#[test]
fn change_function_body_keeps_braces_indentation_crlf_and_one_undo() {
    let source = "fn double(n: i32) -> i32 {\r\n    let value = n * 2;\r\n    value\r\n}";
    let mut w = rust(source);
    keys(&mut w, "\u{1b}cif");
    assert_eq!(w.modal.mode(), Mode::Insert);
    keys(&mut w, "n+n\u{1b}");
    assert_eq!(text(&w), "fn double(n: i32) -> i32 {\r\n    n+n\r\n}");
    keys(&mut w, "u");
    assert_eq!(text(&w), source);
}

#[test]
fn lookahead_includes_line_ten_but_not_eleven_and_does_not_delete_the_gap() {
    for distance in [10, 11] {
        let gap = format!("// before{}", "\n".repeat(distance));
        let source = format!("{gap}fn found() {{}}\nfn other() {{}}\n");
        let mut w = rust(&source);
        keys(&mut w, "\u{1b}daf");
        if distance == 10 {
            assert_eq!(text(&w), format!("{gap}fn other() {{}}\n"));
        } else {
            assert_eq!(text(&w), source);
            assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
        }
    }
}

#[test]
fn dot_recomputes_the_object_using_unsaved_text_and_skips_fake_functions() {
    let mut w = rust("fn first() {}\n// fn fake() {}\nconst S: &str = r#\"fn nope() {}\"#;\n");
    keys(&mut w, "\u{1b}Go");
    keys(&mut w, "fn unsaved() {}\u{1b}ggdaf.");
    assert_eq!(
        text(&w),
        "// fn fake() {}\nconst S: &str = r#\"fn nope() {}\"#;\n\n"
    );
}

#[test]
fn visual_outer_selects_the_innermost_function_and_its_attached_metadata() {
    let mut w = rust(
        "fn outer() {\n    /// docs\n    #[inline]\n    // explanation\n    fn nested() { let s = \"{}\"; }\n    nested();\n}\n",
    );
    keys(&mut w, "\u{1b}2Gf/vafd");
    assert_eq!(text(&w), "fn outer() {\n    nested();\n}\n");
}

#[test]
fn inner_yank_seeks_without_moving_and_puts_only_the_body() {
    let mut w = rust("// here\nfn f() { /* 👩‍💻 */ }\n");
    keys(&mut w, "\u{1b}yif");
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
    keys(&mut w, "P");
    assert_eq!(text(&w), "/* 👩‍💻 */// here\nfn f() { /* 👩‍💻 */ }\n");
}

#[test]
fn incomplete_function_is_not_an_edit_target() {
    let source = "fn incomplete() {\n    let x = 3;\n";
    let mut w = rust(source);
    keys(&mut w, "\u{1b}daf");
    assert_eq!(text(&w), source);
}

#[test]
fn inline_outer_does_not_remove_other_code_on_the_same_line() {
    let mut w = rust("impl X { fn first() {} fn second() {} }");
    keys(&mut w, "\u{1b}daf");
    assert_eq!(text(&w), "impl X {  fn second() {} }");
}
