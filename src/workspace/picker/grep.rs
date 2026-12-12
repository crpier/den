use super::{Candidate, MAX_CANDIDATES, Target, capture_input};
use crate::{document::Document, workspace::Workspace};
use crop::Rope;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const CONTEXT: usize = 6;
const MAX_OUTPUT: usize = 32 * 1024 * 1024;

struct Line {
    number: usize,
    text: String,
    column: Option<usize>,
}

struct FileContext {
    relative: PathBuf,
    label: String,
    lines: Vec<Line>,
    modified: bool,
}

#[derive(Clone)]
pub(in crate::workspace) struct Hit {
    root: Arc<Path>,
    file: Arc<FileContext>,
    index: usize,
    relocated: Option<usize>,
}

impl Hit {
    pub(super) fn path_label(&self) -> &str {
        &self.file.label
    }

    pub(in crate::workspace) fn path(&self) -> PathBuf {
        self.root.join(&self.file.relative)
    }

    pub(in crate::workspace) fn position(&self) -> (usize, usize) {
        let line = &self.file.lines[self.index];
        (
            self.relocated.unwrap_or(line.number - 1),
            line.column.expect("match has a column") - 1,
        )
    }

    pub(super) fn modified(&self) -> bool {
        self.file.modified
    }

    pub(in crate::workspace) fn still_matches(&self, document: &Document) -> bool {
        let (line, column) = self.position();
        document.path() == Some(self.path().as_path())
            && line < document.line_count()
            && column <= self.text().len()
            && document.line_end(line) - document.line_start(line) == self.text().len()
            && document.line_bytes(line).eq(self.text().bytes())
    }

    pub(super) fn relocate(&mut self, line: usize) {
        self.relocated = Some(line);
    }

    pub(super) fn text(&self) -> &str {
        &self.file.lines[self.index].text
    }

    pub(super) fn preview(&self, rows: usize) -> impl Iterator<Item = (usize, &str, bool)> {
        let target = self.file.lines[self.index].number;
        let rows = rows.min(CONTEXT * 2 + 1);
        let first = target.saturating_sub(rows / 2).max(1);
        let start = self.index.saturating_sub(rows / 2);
        self.file.lines[start..]
            .iter()
            .skip_while(move |line| line.number < first)
            .take_while(move |line| line.number < first.saturating_add(rows))
            .filter_map(move |line| {
                // A moved match no longer vouches for its original neighbors.
                if let Some(row) = self.relocated {
                    return (line.number == target).then_some((row + 1, line.text.as_str(), true));
                }
                Some((line.number, line.text.as_str(), line.number == target))
            })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pattern {
    Literal,
    Word,
    Regex { whole_word: bool },
    Todo,
}

#[derive(Clone, Copy, Default)]
pub(in crate::workspace) struct Options {
    pub(in crate::workspace) case: Case,
    pub(in crate::workspace) disk_only: bool,
}

#[derive(Clone, Copy, Default)]
pub(in crate::workspace) enum Case {
    #[default]
    Sensitive,
    Ignore,
    Smart,
}

impl Case {
    pub(in crate::workspace) fn toggle(&mut self) {
        *self = match self {
            Self::Sensitive => Self::Ignore,
            Self::Ignore => Self::Smart,
            Self::Smart => Self::Sensitive,
        };
    }

    pub(in crate::workspace) fn label(self) -> &'static str {
        match self {
            Self::Sensitive => "Aa",
            Self::Ignore => "aa",
            Self::Smart => "Smart",
        }
    }
}

pub(super) struct Inputs {
    options: Options,
    buffers: BTreeMap<PathBuf, Rope>,
}

impl Inputs {
    pub(super) fn new(workspace: &Workspace, options: Options) -> Self {
        let mut buffers = BTreeMap::new();
        if !options.disk_only {
            for (_, document) in workspace.open_documents() {
                if document.is_dirty()
                    && let Some(path) = document.path()
                {
                    buffers.insert(path.to_owned(), document.snapshot());
                }
            }
        }
        Self { options, buffers }
    }
}

pub(super) fn discover(
    root: Arc<Path>,
    query: &str,
    pattern: Pattern,
    inputs: Inputs,
    canceled: &AtomicBool,
) -> io::Result<super::Output> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buffers = inputs.buffers;
    buffers.retain(|path, _| path.starts_with(&root));
    // Let rg decide which paths belong in this search. A modified ignored
    // file must not suddenly become searchable, even if it has no disk hit.
    let mut overrides = BTreeMap::new();
    if !buffers.is_empty() {
        let mut files = Command::new("rg");
        if matches!(pattern, Pattern::Todo) {
            files.args(["--hidden", "--no-require-git", "--glob=!.git"]);
        }
        let (status, paths) = capture_input(
            files
                .current_dir(&root)
                .args(["--no-config", "--files", "--null", "--", "."]),
            "ripgrep",
            MAX_OUTPUT,
            canceled,
            None,
            deadline,
        )?;
        if !matches!(status.code(), Some(0 | 1)) {
            return Err(io::Error::other("ripgrep could not list project files"));
        }
        for path in paths.split(|&b| b == 0).filter(|p| !p.is_empty()) {
            if buffers.is_empty() {
                break;
            }
            if canceled.load(Ordering::Relaxed) {
                return Err(io::Error::other("Picker canceled"));
            }
            let path = Path::new(OsStr::from_bytes(path));
            let path = path.strip_prefix(".").unwrap_or(path);
            if let Some(text) = buffers.remove(&root.join(path)) {
                overrides.insert(path.to_owned(), text);
            }
        }
    }
    if overrides.len() > 64 || overrides.values().map(Rope::byte_len).sum::<usize>() > MAX_OUTPUT {
        return Err(io::Error::other(
            "Over 64 modified files or 32 MiB; Ctrl-d for disk only",
        ));
    }
    let mut candidates = Vec::new();
    let mut remaining = MAX_OUTPUT;
    let mut search = |input: Option<(&Path, Rope)>| -> io::Result<()> {
        let mut command = Command::new("rg");
        match pattern {
            Pattern::Literal => command.arg("--fixed-strings"),
            Pattern::Word => command.args(["--fixed-strings", "--word-regexp"]),
            Pattern::Regex { whole_word: true } => command.arg("--word-regexp"),
            Pattern::Regex { whole_word: false } => &mut command,
            Pattern::Todo => command.args(["--hidden", "--no-require-git", "--glob=!.git"]),
        };
        command.arg(match inputs.options.case {
            Case::Sensitive => "--case-sensitive",
            Case::Ignore => "--ignore-case",
            Case::Smart => "--smart-case",
        });
        let path = input.as_ref().map(|(path, _)| *path);
        let (status, output) = capture_input(
            command
                .current_dir(&root)
                .args([
                    "--no-config",
                    "--color=never",
                    "--no-heading",
                    "--with-filename",
                    "--null",
                    "--line-number",
                    "--column",
                    "--no-context-separator",
                    "--sort=path",
                    "--context",
                ])
                .arg(CONTEXT.to_string())
                .args(["-e", query, "--", if path.is_some() { "-" } else { "." }]),
            "ripgrep",
            remaining,
            canceled,
            input.map(|(_, text)| text),
            deadline,
        )?;
        remaining -= output.len();
        match status.code() {
            Some(0) => parse(&root, &output, canceled, path, &overrides, &mut candidates),
            Some(1) => Ok(()),
            _ => Err(io::Error::other(
                if matches!(pattern, Pattern::Regex { .. }) {
                    "ripgrep could not search (check regex or directory)"
                } else {
                    "ripgrep could not search the worktree"
                },
            )),
        }
    };
    search(None)?;
    for (path, text) in &overrides {
        search(Some((path, text.clone())))?;
    }
    if !overrides.is_empty() {
        candidates.sort_by(|a, b| {
            let (Target::Grep(a), Target::Grep(b)) = (&a.target, &b.target) else {
                unreachable!("only grep results")
            };
            a.file.relative.cmp(&b.file.relative)
        });
    }
    Ok(super::Output::Grep(candidates.into(), overrides.len()))
}

// With --null, each path ends at NUL (even if the path contains a newline).
// Matches then have line:column:text and context records have line-text.
fn parse(
    root: &Arc<Path>,
    mut bytes: &[u8],
    canceled: &AtomicBool,
    buffer: Option<&Path>,
    overrides: &BTreeMap<PathBuf, Rope>,
    candidates: &mut Vec<Candidate>,
) -> io::Result<()> {
    let malformed = || io::Error::other("Unexpected ripgrep output");
    let positive = |field: &[u8]| {
        std::str::from_utf8(field)
            .ok()
            .and_then(|field| field.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .ok_or_else(malformed)
    };
    let mut file: Option<FileContext> = None;
    while !bytes.is_empty() {
        if canceled.load(Ordering::Relaxed) {
            return Err(io::Error::other("Picker canceled"));
        }
        let (path, rest) = split(bytes, 0).ok_or_else(malformed)?;
        let path = Path::new(OsStr::from_bytes(path));
        let path = path.strip_prefix(".").unwrap_or(path);
        let (record, rest) = split(rest, b'\n').ok_or_else(malformed)?;
        bytes = rest;
        let path = match buffer {
            Some(path) => path,
            None if overrides.contains_key(path) => continue,
            None => path,
        };
        let sep = record
            .iter()
            .position(|byte| !byte.is_ascii_digit())
            .ok_or_else(malformed)?;
        let number = positive(&record[..sep])?;
        let (column, text) = match record[sep] {
            b':' => {
                let (column, text) = split(&record[sep + 1..], b':').ok_or_else(malformed)?;
                (Some(positive(column)?), text)
            }
            b'-' => (None, &record[sep + 1..]),
            _ => return Err(malformed()),
        };
        if file.as_ref().is_none_or(|f| f.relative != path) {
            if let Some(file) = file.take() {
                add_hits(root, file, candidates)?;
            }
            file = Some(FileContext {
                relative: path.to_owned(),
                label: path.to_string_lossy().into_owned(),
                lines: Vec::new(),
                modified: buffer.is_some(),
            });
        }
        file.as_mut().unwrap().lines.push(Line {
            number,
            text: String::from_utf8_lossy(text.strip_suffix(b"\r").unwrap_or(text)).into_owned(),
            column,
        });
    }
    if let Some(file) = file {
        add_hits(root, file, candidates)?;
    }
    Ok(())
}

fn split(bytes: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let at = bytes.iter().position(|&byte| byte == delimiter)?;
    Some((&bytes[..at], &bytes[at + 1..]))
}

fn add_hits(
    root: &Arc<Path>,
    file: FileContext,
    candidates: &mut Vec<Candidate>,
) -> io::Result<()> {
    let file = Arc::new(file);
    for (index, line) in file
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.column.is_some())
    {
        if candidates.len() == MAX_CANDIDATES {
            return Err(io::Error::other("ripgrep exceeds 250,000 matching lines"));
        }
        candidates.push(Candidate {
            label: format!("{}:{}", file.label, line.number),
            target: Target::Grep(Hit {
                root: root.clone(),
                file: file.clone(),
                index,
                relocated: None,
            }),
        });
    }
    Ok(())
}
