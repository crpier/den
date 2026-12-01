//! Delimiter and line-comment conventions shared by editing commands.
use std::path::Path;

pub(crate) fn pair(c: char) -> Option<(char, char)> {
    Some(match c {
        '(' | ')' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        '{' | '}' => ('{', '}'),
        '<' | '>' => ('<', '>'),
        '\'' | '"' | '`' => (c, c),
        _ => return None,
    })
}

pub(crate) fn comment_prefix(path: Option<&Path>) -> Option<&'static str> {
    let path = path?;
    if matches!(path.file_name()?.to_str()?, "Makefile" | "Dockerfile") {
        return Some("#");
    }
    Some(match path.extension()?.to_str()? {
        "rs" | "c" | "h" | "cpp" | "cc" | "hpp" | "js" | "jsx" | "ts" | "tsx" | "go" | "java"
        | "swift" | "kt" | "zig" | "qml" => "//",
        "py" | "pyi" | "sh" | "bash" | "zsh" | "fish" | "rb" | "toml" | "yaml" | "yml" | "r"
        | "R" => "#",
        "lua" | "sql" | "hs" => "--",
        "ini" | "asm" | "el" | "lisp" => ";",
        _ => return None,
    })
}
