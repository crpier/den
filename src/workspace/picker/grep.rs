use super::{Candidate, MAX_CANDIDATES, Target, capture};
use std::{
    ffi::OsStr,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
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
}

#[derive(Clone)]
pub(in crate::workspace) struct Hit {
    root: Arc<Path>,
    file: Arc<FileContext>,
    index: usize,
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
            line.number - 1,
            line.column.expect("match has a column") - 1,
        )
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
            .map(move |line| (line.number, line.text.as_str(), line.number == target))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Pattern {
    Literal,
    Word,
    Regex { whole_word: bool },
    Todo,
}

pub(super) fn discover(
    root: Arc<Path>,
    query: &str,
    pattern: Pattern,
    canceled: &AtomicBool,
) -> io::Result<Arc<[Candidate]>> {
    let mut command = Command::new("rg");
    match pattern {
        Pattern::Literal => command.args(["--fixed-strings", "--case-sensitive"]),
        Pattern::Word => command.args(["--fixed-strings", "--case-sensitive", "--word-regexp"]),
        Pattern::Regex { whole_word } => {
            if whole_word {
                command.arg("--word-regexp");
            }
            command.arg("--smart-case")
        }
        Pattern::Todo => command.args([
            "--case-sensitive",
            "--hidden",
            "--no-require-git",
            "--glob=!.git",
        ]),
    };
    let (status, output) = capture(
        command
            .current_dir(&*root)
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
            .args(["-e", query, "--", "."]),
        "ripgrep",
        MAX_OUTPUT,
        canceled,
    )?;
    match status.code() {
        Some(0) => parse(root, &output, canceled),
        Some(1) => Ok(Arc::new([])),
        _ => Err(io::Error::other(
            if matches!(pattern, Pattern::Regex { .. }) {
                "ripgrep could not search (check regex or directory)"
            } else {
                "ripgrep could not search the worktree"
            },
        )),
    }
}

// With --null, each path ends at NUL (even if the path contains a newline).
// Matches then have line:column:text and context records have line-text.
fn parse(root: Arc<Path>, mut bytes: &[u8], canceled: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
    let malformed = || io::Error::other("Unexpected ripgrep output");
    let positive = |field: &[u8]| {
        std::str::from_utf8(field)
            .ok()
            .and_then(|field| field.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .ok_or_else(malformed)
    };
    let mut candidates = Vec::new();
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
                add_hits(&root, file, &mut candidates)?;
            }
            file = Some(FileContext {
                relative: path.to_owned(),
                label: path.to_string_lossy().into_owned(),
                lines: Vec::new(),
            });
        }
        file.as_mut().unwrap().lines.push(Line {
            number,
            text: String::from_utf8_lossy(text.strip_suffix(b"\r").unwrap_or(text)).into_owned(),
            column,
        });
    }
    if let Some(file) = file {
        add_hits(&root, file, &mut candidates)?;
    }
    Ok(candidates.into())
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
            }),
        });
    }
    Ok(())
}
