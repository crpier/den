//! Quoted relative paths, independent of language servers and the project root.
use super::{Candidate, Kind};
use crate::{document::Document, lsp::CompletionResponse};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

const MAX_CONTEXT: usize = 4096;
const MAX_ENTRIES: usize = 4096;
const MAX_RESULTS: usize = 64;

pub(super) fn prefix(document: &Document, cursor: usize) -> Option<(usize, PathBuf, String)> {
    let parent = document.path()?.parent()?;
    let line = document.line_of(cursor);
    let start = document.line_start(line);
    if cursor - start > MAX_CONTEXT {
        return None;
    }
    let source = document.snapshot();
    if cursor < document.line_end(line) && source.byte(cursor) != b'"' {
        return None; // Never clobber or duplicate text to the right of the caret.
    }
    let before = document.slice(start..cursor);
    let mut open = None;
    let mut escaped = false;
    for (i, ch) in before.char_indices() {
        match ch {
            '"' if !escaped => open = if open.is_none() { Some(i + 1) } else { None },
            _ => {}
        }
        escaped = ch == '\\' && !escaped;
    }
    let at = open?;
    let path = &before[at..];
    if !(path.starts_with("./") || path.starts_with("../"))
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let last = path.rfind('/')? + 1;
    let segment = start + at + last;
    source
        .byte_slice(..)
        .is_grapheme_boundary(segment)
        .then(|| (segment, parent.join(&path[..last]), path[last..].into()))
}

pub(super) enum Context {
    Quoted,
    Command { directories_only: bool },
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
                    || matches!(self.context, Context::Quoted) && label.contains(['"', '\\'])
                    || matches!(self.context, Context::Command { .. }) && label.trim() != label
                    || label.chars().any(char::is_control)
                {
                    continue;
                }
                let Ok(ty) = entry.file_type() else {
                    continue;
                };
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
        fs::write(root.path().join("α.png"), "").unwrap();
        fs::write(root.path().join("a\"b"), "").unwrap();
        fs::write(root.path().join(".hidden"), "").unwrap();
        fs::write(src.join("elsewhere.png"), "").unwrap();
        let path = src.join("main.rs");
        fs::write(&path, "include_bytes!(\"../\")").unwrap();
        let doc = Document::open(&path).unwrap();
        let cursor = doc.len() - 2;
        let (start, directory, query) = prefix(&doc, cursor).unwrap();
        assert_eq!(start, cursor);
        let response = PathCompletionRequest {
            context: Context::Quoted,
            id: 1,
            directory,
            start,
            query,
        }
        .run();
        let labels: Vec<_> = response
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(labels, ["assets/", "src/", "α.png"]);
        assert!(prefix(&doc, cursor - 1).is_none());
        assert!(prefix(&doc, cursor + 1).is_none());
    }
}
