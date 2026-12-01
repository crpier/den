use super::*;

#[test]
fn only_whole_tags_in_tree_sitter_comments_get_the_todo_role() {
    for (path, text) in [
        (
            "a.rs",
            "//! TODO keep\nconst S: &str = \"HACK\"; /* FIXME now */ // TODO_LATER\n",
        ),
        (
            "a.py",
            "msg = \"# HACK\" # TODO keep\n# FIXME now TODO_LATER\n",
        ),
        (
            "a.lua",
            "local msg = \"-- HACK\" -- TODO keep\n--[[ FIXME now TODO_LATER ]]\n",
        ),
        (
            "a.toml",
            "msg = \"# HACK\" # TODO keep\n# FIXME now TODO_LATER\n",
        ),
        (
            "a.md",
            "HACK in text.\n\n```rust\n// TODO keep\n/* FIXME now TODO_LATER */\n```\n",
        ),
    ] {
        let language = Language::for_path(Path::new(path)).unwrap();
        let spans = highlight(language, text, &AtomicUsize::new(0)).unwrap();
        let tags: Vec<_> = spans
            .iter()
            .filter_map(|span| (span.role == Role::Todo).then_some(&text[span.start..span.end]))
            .collect();
        assert_eq!(tags, ["TODO", "FIXME"], "{path}");
        assert_eq!(
            role_at(&spans, text.find("keep").unwrap()),
            Some(Role::Comment)
        );
    }
}

#[test]
fn todo_role_wins_over_semantic_color_for_comment_tags() {
    let text = "// TODO fix";
    let spans = highlight(Language::Rust, text, &AtomicUsize::new(0)).unwrap();
    let semantic = [Span {
        start: 0,
        end: text.len(),
        role: Role::Comment,
    }];
    let layers = Layers {
        syntax: &spans,
        semantic: &semantic,
    };
    assert_eq!(layers.role_at(3), Some(Role::Todo));
    assert_eq!(layers.role_at(8), Some(Role::Comment));
}
