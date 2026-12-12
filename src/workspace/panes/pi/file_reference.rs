//! Working-file references in Pi's live transcript and saved history reader.
use std::{
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

use url::Url;

use super::{Effect, Workspace};
use crate::document::{
    is_web_url,
    rendered_markdown::{Mark, PiBlock, PiTone, RenderedMarkdown},
};

use super::super::{
    LocalPath, OpenIntent,
    file_reference::{MAX_REFERENCE_LINE, Reference, parse_reference, reference_at},
};

#[cfg(test)]
mod tests;

pub(in crate::workspace::panes) struct WorkingPath {
    name: String,
    markdown: bool,
    directory: PathBuf,
    session: Option<PathBuf>,
}

impl WorkingPath {
    pub(in crate::workspace::panes) fn resolve(self) -> io::Result<PathBuf> {
        let directory = if Path::new(&self.name).is_relative()
            && !self.name.starts_with("~/")
            && let Some(path) = self.session
        {
            session_directory(&path)?
        } else {
            self.directory
        };
        working_path(&directory, &self.name, self.markdown).map_err(io::Error::other)
    }
}

fn session_directory(path: &Path) -> io::Result<PathBuf> {
    // Native Pi can resume in a different checkout from the process launch
    // directory. The session header, not its storage folder, owns that cwd.
    let file = super::history::history_file(&path.canonicalize()?)?;
    let mut line = Vec::new();
    BufReader::new(file)
        .take(64 * 1024)
        .read_until(b'\n', &mut line)?;
    let missing = || io::Error::other("Cannot verify the Pi checkout from its session header");
    if !line.ends_with(b"\n") {
        return Err(missing());
    }
    let header: serde_json::Value = serde_json::from_slice(&line).map_err(|_| missing())?;
    let cwd = header["cwd"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    if header["type"] != "session" {
        return Err(missing());
    }
    cwd.ok_or_else(missing)
}

impl Workspace {
    pub(in crate::workspace::panes) fn follow_pi_file_reference(
        &mut self,
        with_line: bool,
    ) -> Option<Effect> {
        let rendered = self.document.rendered_markdown()?;
        let cursor = self.view.cursor;
        let link = rendered.link_at(cursor);
        let row = self.cursor_line();
        let start = self.document.line_start(row);
        let end = self.document.line_end(row);
        let (reference, markdown) = if let Some(target) = link {
            (link_reference(target, with_line), true)
        } else if let Some(path) = tool_path(rendered, start, cursor) {
            (
                Ok(Reference {
                    name: path.to_owned(),
                    position: None,
                }),
                false,
            )
        } else {
            if end - start > MAX_REFERENCE_LINE {
                return self
                    .reject_file_reference("Line is too long to follow a Pi file reference");
            }
            let text = self.document.snapshot().byte_slice(start..end).to_string();
            let reference = code_reference(rendered, &text, start, cursor, with_line)
                .unwrap_or_else(|| reference_at(&text, cursor - start, with_line));
            (
                reference.and_then(|reference| hash_line(reference, with_line)),
                false,
            )
        };
        let reference = match reference {
            Ok(reference) => reference,
            Err(error) => return self.reject_file_reference(error),
        };
        if is_web_url(&reference.name) {
            return self.open_reference(reference.name, reference.position, with_line, false);
        }
        let Some((generation, directory)) = self.attached_pi_directory() else {
            return self.reject_file_reference("Attach a Pi session to resolve transcript paths");
        };
        let history_dir = self.pi_history_directory();
        let target = WorkingPath {
            name: reference.name,
            markdown,
            directory: history_dir.unwrap_or(directory).to_owned(),
            session: if history_dir.is_none() {
                self.pi.session_file.clone()
            } else {
                None
            },
        };
        self.request_local_target(
            LocalPath::Pi(target),
            None,
            OpenIntent::FileReference {
                position: reference.position,
                render: false,
                pi_generation: Some(generation),
                origin: self.lookup_origin(),
            },
        )
    }
}

fn tool_path(rendered: &RenderedMarkdown, line: usize, cursor: usize) -> Option<&str> {
    let rows = &rendered.pi_blocks;
    let (header, block) = rows.get(
        rows.partition_point(|&(offset, _)| offset <= line)
            .checked_sub(1)?,
    )?;
    let PiBlock::Tool { key, .. } = block else {
        return None;
    };
    // Never redirect a path printed in a tool's output to that tool's input path.
    (*header == line || rendered.pi_tone_at(cursor) == PiTone::Path)
        .then(|| rendered.pi_details.get(key)?.path.as_deref())?
}

fn code_reference(
    rendered: &RenderedMarkdown,
    text: &str,
    start: usize,
    cursor: usize,
    with_line: bool,
) -> Option<Result<Reference, &'static str>> {
    let code = |offset| rendered.marks_at(start + offset) & Mark::Code as u8 != 0;
    let cursor = cursor - start;
    if cursor >= text.len() || !code(cursor) {
        return None;
    }
    let from = text[..cursor]
        .char_indices()
        .rev()
        .take_while(|&(offset, _)| code(offset))
        .last()
        .map_or(cursor, |(offset, _)| offset);
    let to = text[cursor..]
        .char_indices()
        .take_while(|&(offset, _)| code(cursor + offset))
        .last()
        .map_or(cursor, |(offset, ch)| cursor + offset + ch.len_utf8());
    let span = &text[from..to];
    if !span.contains(' ') {
        return None;
    }
    // With blanks, an explicit path prefix or a directory component before
    // the first blank distinguishes a filename from `cat ./some/file`.
    let first = span.split_once(' ')?.0;
    if !first.contains('/') {
        return None;
    }
    let escaped = span.replace(' ', "\\ ");
    Some(parse_reference(&escaped, &text[to..], with_line))
}

fn link_reference(target: &str, with_line: bool) -> Result<Reference, &'static str> {
    if is_web_url(target) {
        return Ok(Reference {
            name: target.to_owned(),
            position: None,
        });
    }
    // Parse a local Markdown link before URL decoding: %3A and %23 can be
    // literal filename characters, not coordinates.
    let (name, position) = match target.rsplit_once(':') {
        Some((_, suffix))
            if suffix
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_digit()) =>
        {
            let (path, number) = target.split_once(':').ok_or("Invalid Pi file reference")?;
            let position = parse_reference(&format!("file:{number}"), "", with_line)?.position;
            (path, position)
        }
        _ => (target, None),
    };
    hash_line(
        Reference {
            name: name.to_owned(),
            position,
        },
        with_line,
    )
}

fn hash_line(mut reference: Reference, with_line: bool) -> Result<Reference, &'static str> {
    let Some((name, suffix)) = reference.name.rsplit_once("#L") else {
        return Ok(reference);
    };
    let number = suffix.split_once("-L").map_or(suffix, |(first, _)| first);
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(reference);
    }
    let position = parse_reference(&format!("file:{number}"), "", with_line)?.position;
    reference.name = name.to_owned();
    reference.position = position.or(reference.position);
    Ok(reference)
}

fn working_path(directory: &Path, name: &str, markdown: bool) -> Result<PathBuf, &'static str> {
    if name.is_empty() || name.starts_with("//") || name.chars().any(char::is_control) {
        return Err("Expected a local Pi file reference");
    }
    let (base, name) = if let Some(tail) = name.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        (
            home.ok_or("Cannot resolve ~ without an absolute HOME")?,
            tail.trim_start_matches('/'),
        )
    } else {
        (directory.to_owned(), name)
    };
    if markdown {
        if name.starts_with(['#', '?']) || Url::parse(name).is_ok() || name.contains('\\') {
            return Err("Expected a local Pi file link");
        }
        let base =
            Url::from_directory_path(base).map_err(|_| "Cannot resolve Pi working directory")?;
        base.join(name)
            .ok()
            .and_then(|target| target.to_file_path().ok())
            .ok_or("Invalid Pi file link")
    } else if base.is_absolute() || Path::new(name).is_absolute() {
        Ok(base.join(name))
    } else {
        Err("Cannot resolve Pi working directory")
    }
}
