use den::{document::Document, editing::Input, workspace::Workspace};

fn apply(source: &str, keys: &str) -> Workspace {
    let mut workspace = Workspace::new(Document::from_text(source));
    workspace.handle(Input::Escape);
    for key in keys.chars() {
        workspace.handle(Input::Char(key));
    }
    workspace
}

fn text(workspace: &Workspace) -> String {
    workspace.document.snapshot().to_string()
}

#[test]
fn each_object_seeks_through_line_ten_but_not_eleven() {
    for (keys, target, rest) in [
        ("daw", "word", ""),
        ("diW", "word!", ""),
        ("da(", "(pair)", ""),
        ("di\"", "\"quote\"", "\"\""),
        ("dap", "paragraph", ""),
    ] {
        for distance in [10, 11] {
            let gap = " \r\n".repeat(distance);
            let source = format!("{gap}  {target}");
            let w = apply(&source, keys);
            let expected = if distance == 11 {
                assert_eq!((w.cursor_line(), w.cursor_column()), (0, 0));
                source
            } else if keys == "dap" {
                gap
            } else {
                format!("{gap}  {rest}")
            };
            assert_eq!(text(&w), expected, "{keys} at {distance}");
        }
    }
}

#[test]
fn pairs_prefer_the_enclosing_match_then_the_first_complete_pair_ahead() {
    assert_eq!(text(&apply("(x (nested))", "ldi(")), "()");
    assert_eq!(text(&apply("(x (nested))", "5l2di(")), "()");
    assert_eq!(
        text(&apply("lead (x (nested)) (later)", "da(")),
        "lead  (later)"
    );
    assert_eq!(
        text(&apply("lead (unclosed (ok)", "da(")),
        "lead (unclosed "
    );
    assert_eq!(text(&apply("lead (x\nbody\n) end", "di(")), "lead () end");
}

#[test]
fn quote_seek_is_escape_aware_and_visual_applies_only_to_the_match() {
    let source = "\"earlier\" x \\\"ignored\n  \"a\\\"👩‍💻\" keep";
    assert_eq!(
        text(&apply(source, "fxxvi\"d")),
        "\"earlier\"  \\\"ignored\n  \"\" keep"
    );
}

#[test]
fn failed_lookup_preserves_selection_and_standalone_surround_does_not_seek() {
    assert_eq!(text(&apply("first second", "vli\"d")), "rst second");
    assert_eq!(text(&apply("ahead (body)", "ds)")), "ahead (body)");
}

#[test]
fn counted_words_start_at_the_next_match_without_including_the_gap() {
    assert_eq!(
        text(&apply("  \n    one two three", "2diw")),
        "  \n     three"
    );
}
