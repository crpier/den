//! Explicit editor paths and command arguments, independent of language servers.
use super::{Candidate, Kind, Workspace};
use crate::{document::Document, lsp::CompletionResponse};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_CONTEXT: usize = 4096;
const MAX_ENTRIES: usize = 4096;
const MAX_RESULTS: usize = 64;

pub(super) struct Prefix {
    pub(super) context: Context,
    pub(super) start: usize,
    pub(super) directory: PathBuf,
    pub(super) query: String,
}

pub(super) fn token_boundary(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '`' | '"' | '\''
        )
}

fn plain_char(ch: char) -> bool {
    !token_boundary(ch) && !ch.is_control() && ch != '\\'
}

impl Workspace {
    pub(in crate::workspace) fn editor_path_base(&self) -> Option<&Path> {
        if self.document.is_pi_draft() {
            return self.attached_pi_directory().map(|(_, directory)| directory);
        }
        self.document
            .path()
            .and_then(Path::parent)
            .or(self.launch_directory.as_deref())
    }
}

pub(super) fn prefix(document: &Document, cursor: usize, base: Option<&Path>) -> Option<Prefix> {
    let line = document.line_of(cursor);
    let start = document.line_start(line);
    if cursor - start > MAX_CONTEXT {
        return None;
    }
    let source = document.snapshot();
    let end = document.line_end(line);
    let after = if cursor < end {
        source.byte_slice(cursor..end).chars().next()
    } else {
        None
    };
    let before = document.slice(start..cursor);
    let (at, context) = if let Some(at) = open_double_quote(&before) {
        if after.is_some_and(|ch| ch != '"') {
            return None;
        }
        (at, Context::Quoted)
    } else {
        if after.is_some_and(|ch| !token_boundary(ch) || matches!(ch, '(' | '[' | '{' | '<')) {
            return None; // Never duplicate the unfinished part of a path.
        }
        let field = before.split_whitespace().next_back().unwrap_or_default();
        if field.contains("://") || field.starts_with("//") {
            return None; // A URL may contain delimiters such as brackets in its query.
        }
        let at = before
            .char_indices()
            .rfind(|&(_, ch)| token_boundary(ch))
            .map_or(0, |(i, ch)| i + ch.len_utf8());
        (at, Context::Plain)
    };
    let path = &before[at..];
    if path.starts_with("//")
        || !(path.starts_with('/') || path.starts_with("./") || path.starts_with("../"))
        || !context.accepts(path)
    {
        return None;
    }
    let last = path.rfind('/')? + 1;
    let segment = start + at + last;
    if !source.is_grapheme_boundary(segment) {
        return None;
    }
    let directory = Path::new(&path[..last]);
    Some(Prefix {
        context,
        start: segment,
        directory: if directory.is_absolute() {
            directory.to_owned()
        } else {
            base?.join(directory)
        },
        query: path[last..].into(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Context {
    Quoted,
    Plain,
    Command { directories_only: bool },
}

impl Context {
    fn accepts(self, path: &str) -> bool {
        match self {
            Self::Plain => path.chars().all(plain_char),
            Self::Quoted => !path.contains(['"', '\\']) && !path.chars().any(char::is_control),
            Self::Command { .. } => path.trim() == path && !path.chars().any(char::is_control),
        }
    }
}

pub(super) fn open_double_quote(text: &str) -> Option<usize> {
    let mut open = None;
    let mut escaped = false;
    for (i, ch) in text.char_indices() {
        if ch == '"' && !escaped {
            open = if open.is_none() { Some(i + 1) } else { None };
        }
        escaped = ch == '\\' && !escaped;
    }
    open
}

pub(in crate::workspace) fn inserted_path(
    path: &Path,
    base: Option<&Path>,
    document: &Document,
    caret: usize,
) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let text = if let Some(relative) = base.and_then(|base| path.strip_prefix(base).ok()) {
        format!("./{}", relative.to_str()?)
    } else {
        path.to_str()?.to_owned()
    };
    let start = document.line_start(document.line_of(caret));
    let in_quotes =
        caret - start <= MAX_CONTEXT && open_double_quote(&document.slice(start..caret)).is_some();
    if in_quotes {
        Context::Quoted.accepts(&text).then_some(text)
    } else if Context::Plain.accepts(&text) {
        Some(text)
    } else {
        Context::Quoted
            .accepts(&text)
            .then(|| format!("\"{text}\""))
    }
}

pub struct PathCompletionRequest {
    pub(super) context: Context,
    pub(super) id: u64,
    pub(super) directory: PathBuf,
    pub(super) start: usize,
    pub(super) query: String,
}

impl PathCompletionRequest {
    pub(in crate::workspace) fn command(
        id: u64,
        directory: PathBuf,
        start: usize,
        query: String,
        directories_only: bool,
    ) -> Self {
        Self {
            context: Context::Command { directories_only },
            id,
            directory,
            start,
            query,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn run(self) -> CompletionResponse {
        let until = Instant::now() + Duration::from_millis(75);
        let mut items = Vec::new();
        if let Ok(entries) = fs::read_dir(self.directory) {
            for entry in entries.take(MAX_ENTRIES) {
                if Instant::now() >= until {
                    break;
                }
                let Ok(entry) = entry else {
                    continue;
                };
                let Ok(mut label) = entry.file_name().into_string() else {
                    continue;
                };
                if !label.starts_with(&self.query)
                    || (label.starts_with('.') && !self.query.starts_with('.'))
                    || label.len() > 255
                    || !self.context.accepts(&label)
                {
                    continue;
                }
                let Ok(mut ty) = entry.file_type() else {
                    continue;
                };
                if ty.is_symlink() && !matches!(self.context, Context::Command { .. }) {
                    let Ok(metadata) = fs::metadata(entry.path()) else {
                        continue;
                    };
                    ty = metadata.file_type();
                }
                let kind = if ty.is_dir() {
                    label.push('/');
                    Kind::Folder
                } else if ty.is_file()
                    && !matches!(
                        self.context,
                        Context::Command {
                            directories_only: true
                        }
                    )
                {
                    Kind::File
                } else {
                    continue;
                };
                if label == self.query {
                    continue;
                }
                items.push(Candidate {
                    kind,
                    filter: label.clone(),
                    replacement: label.clone(),
                    label,
                    start: self.start,
                    suffix: None,
                    detail: None,
                    call: None,
                    documentation: None,
                    import: None,
                });
            }
        }
        items.sort_unstable_by(|a, b| a.label.cmp(&b.label));
        items.truncate(MAX_RESULTS);
        CompletionResponse {
            id: self.id,
            items,
            startup_retry: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_reads_only_the_quoted_relative_directory() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::create_dir(root.path().join("assets")).unwrap();
        std::os::unix::fs::symlink("assets", root.path().join("linked")).unwrap();
        fs::write(root.path().join("a file.txt"), "").unwrap();
        fs::write(root.path().join("α.png"), "").unwrap();
        fs::write(root.path().join("a\"b"), "").unwrap();
        fs::write(root.path().join(".hidden"), "").unwrap();
        fs::write(src.join("elsewhere.png"), "").unwrap();
        let path = src.join("main.rs");
        fs::write(&path, "include_bytes!(\"../\")").unwrap();
        let doc = Document::open(&path).unwrap();
        let cursor = doc.len() - 2;
        let base = path.parent();
        let prefix_at = |cursor| prefix(&doc, cursor, base);
        let prefix = prefix_at(cursor).unwrap();
        assert_eq!(prefix.start, cursor);
        let response = PathCompletionRequest {
            context: prefix.context,
            id: 1,
            directory: prefix.directory,
            start: prefix.start,
            query: prefix.query,
        }
        .run();
        let labels: Vec<_> = response
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(
            labels,
            ["a file.txt", "assets/", "linked/", "src/", "α.png"]
        );
        assert!(prefix_at(cursor - 1).is_none());
        assert!(prefix_at(cursor + 1).is_none());
    }

    #[test]
    fn tokens_must_be_explicit_and_end_at_the_caret() {
        let base = Path::new("/repo/sub");
        let at = |text: &str| {
            let (before, after) = text.split_once('|').unwrap();
            let doc = Document::from_text(&format!("{before}{after}"));
            prefix(&doc, before.len(), Some(base))
        };
        for (text, directory, query) in [
            ("Use `./assets/α|` next", "/repo/sub/./assets/", "α"),
            ("open (../assets/|)", "/repo/sub/../assets/", ""),
            ("/usr/bi|", "/usr/", "bi"),
            ("/|", "/", ""),
            ("include_str!(\"/two words/fi|\")", "/two words/", "fi"),
        ] {
            let result = at(text).unwrap_or_else(|| panic!("missing path for {text}"));
            assert_eq!(result.directory, Path::new(directory), "{text}");
            assert_eq!(result.query, query, "{text}");
            assert_eq!(
                result.start,
                text.find('|').unwrap() - query.len(),
                "{text}"
            );
        }
        for text in [
            "src/ma|",
            "\"src/ma|\"",
            "https://example.test/ma|",
            "https://example.test/?q=[/usr/bi|]",
            "//example.test/ma|",
            "https://example.test/#./ma|",
            "use ./ma|in.rs",
            "\"./ma|in.rs\"",
        ] {
            assert!(at(text).is_none(), "{text}");
        }
        assert!(prefix(&Document::from_text("./a"), 3, None).is_none());
        assert!(prefix(&Document::from_text("/a"), 2, None).is_some());
    }

    #[test]
    fn insertion_uses_an_explicit_relative_path_or_an_exact_absolute_path() {
        let plain = Document::from_text("");
        let quote = Document::from_text("\"\"");
        let base = Some(Path::new("/repo/sub"));
        assert_eq!(
            inserted_path(Path::new("/repo/sub/α.rs"), base, &plain, 0).as_deref(),
            Some("./α.rs")
        );
        assert_eq!(
            inserted_path(Path::new("/repo/sibling/main.rs"), base, &plain, 0).as_deref(),
            Some("/repo/sibling/main.rs")
        );
        assert_eq!(
            inserted_path(Path::new("/repo/sub/α β.rs"), base, &plain, 0).as_deref(),
            Some("\"./α β.rs\"")
        );
        assert_eq!(
            inserted_path(Path::new("/repo/sub/α β.rs"), base, &quote, 1).as_deref(),
            Some("./α β.rs")
        );
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let invalid = Path::new(OsStr::from_bytes(b"/repo/sub/bad\xFF"));
        assert!(inserted_path(invalid, base, &plain, 0).is_none());
        assert!(inserted_path(Path::new("/repo/sub/bad\nfile"), base, &plain, 0).is_none());
    }
}
