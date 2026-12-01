//! Bounded, read-only blame of the live file and historical first parents.
use super::super::{SOURCE_LIMIT, added_rows, checked_git, compare, hunk_span};
use super::Output;
use crop::Rope;
use std::{
    ffi::{OsStr, OsString},
    ops::Range,
    os::unix::ffi::OsStrExt,
    path::Path,
};

const MAX_FILE_ROWS: usize = 4096;
const FILE_BLAME_BYTES: usize = 8 * SOURCE_LIMIT;

pub(crate) struct BlameTable {
    pub rows: Vec<BlameRow>,
}

pub(crate) struct BlameRow {
    pub author: String,
    pub commit: String,
    pub text: String,
    pub(super) target: Option<BlameTarget>,
}

pub(crate) struct FullBlame {
    pub text: String,
    pub(super) target: Option<BlameTarget>,
}

#[derive(Clone)]
pub(super) struct BlameTarget {
    hash: String,
    filename: String, // Git's repository-relative, possibly quoted filename.
    row: Option<usize>,
    previous: Option<String>,
}

pub(super) async fn line(
    directory: &Path,
    name: &OsStr,
    text: &Rope,
    row: usize,
    full: bool,
) -> Result<Output, String> {
    let (head, baseline) = head_blob(directory, name).await?;
    let patch = against_live(baseline, text.to_string()).await?;
    let Some(row) = patch.to_parent(row, false) else {
        return Ok(if full {
            Output::FullBlame(
                FullBlame {
                    text: "Uncommitted line".into(),
                    target: None,
                },
                false,
            )
        } else {
            Output::Blame("Uncommitted line".into())
        });
    };
    let data = porcelain(directory, name, &head, Some(row)).await?;
    let data = String::from_utf8_lossy(&data);
    let line = PorcelainLine::read(&mut data.split_terminator('\n'))?;
    if full {
        Ok(Output::FullBlame(details(directory, &line).await?, false))
    } else {
        Ok(Output::Blame(format!(
            "{} · {}\n{}",
            &line.hash[..8],
            line.author(),
            line.summary
                .unwrap_or("No commit subject")
                .chars()
                .take(512)
                .collect::<String>()
        )))
    }
}

pub(super) async fn file(
    directory: &Path,
    name: &OsStr,
    text: &Rope,
    row: usize,
) -> Result<Output, String> {
    if text.line_len() > MAX_FILE_ROWS {
        return Err("file blame supports up to 4096 lines; use gL to blame one line".into());
    }
    let (head, baseline) = head_blob(directory, name).await?;
    if baseline
        .strip_suffix(b"\n")
        .unwrap_or(&baseline)
        .split(|&byte| byte == b'\n')
        .take(MAX_FILE_ROWS + 1)
        .count()
        > MAX_FILE_ROWS
    {
        return Err("file at HEAD exceeds 4096 lines; use gL to blame one line".into());
    }
    let live = text.to_string();
    let patch = against_live(baseline, live.clone()).await?;
    let data = porcelain(directory, name, &head, None).await?;
    let data = String::from_utf8_lossy(&data);
    let mut records = data.split_terminator('\n').peekable();
    let mut committed = Vec::new();
    while records.peek().is_some() {
        if committed.len() >= MAX_FILE_ROWS {
            return Err("too many blamed lines".into());
        }
        let line = PorcelainLine::read(&mut records)?;
        if line.final_row != committed.len() {
            return Err("unexpected order in Git blame result".into());
        }
        committed.push((line.author(), line.hash[..8].to_owned(), line.target()));
    }
    let rows = live
        .split_terminator('\n')
        .enumerate()
        .map(|(row, text)| {
            let record = patch
                .to_parent(row, false)
                .and_then(|row| committed.get(row));
            let (author, commit, target) = match record {
                Some((author, commit, target)) => {
                    (author.clone(), commit.clone(), Some(target.clone()))
                }
                None => ("Uncommitted".into(), "—".into(), None),
            };
            BlameRow {
                author,
                commit,
                target,
                text: text.strip_suffix('\r').unwrap_or(text).into(),
            }
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return Err("no content to blame".into());
    }
    Ok(Output::BlameFile(BlameTable { rows }, row))
}

pub(super) async fn first_parent(directory: &Path, target: BlameTarget) -> Result<Output, String> {
    let parent = format!("{}^1", target.hash);
    let oid = revision(directory, &parent)
        .await
        .map_err(|_| "no first parent is available for this commit")?;
    let mut parent_target = BlameTarget {
        hash: oid,
        filename: target.filename.clone(),
        row: None,
        previous: None,
    };
    if let Some((hash, path)) = target
        .previous
        .as_deref()
        .and_then(|item| item.split_once(' '))
        && hash == parent_target.hash
    {
        parent_target.filename = path.into();
    }
    let prefix = format!("First parent · {}\n", parent_target.hash);
    let note = if let Some(row) = target.row {
        let new = historical_blob(directory, &target.hash, &target.filename).await?;
        match historical_blob(directory, &parent_target.hash, &parent_target.filename).await {
            Ok(old) if is_utf8_text(&old) && is_utf8_text(&new) => {
                let patch = compare(old, move |_| Ok(new), "--unified=0").await?;
                if let Some(row) = LineMap::parse(&patch)?.to_parent(row, true) {
                    let root = checked_git(
                        directory,
                        &["rev-parse", "--show-toplevel"],
                        None,
                        16 * 1024,
                    )
                    .await?;
                    let root = root
                        .strip_suffix(b"\n")
                        .ok_or("invalid Git worktree root")?;
                    let root = Path::new(OsStr::from_bytes(root));
                    let filename =
                        blame_path(&parent_target.filename).ok_or("invalid quoted blame path")?;
                    let data = porcelain(
                        root,
                        OsStr::from_bytes(&filename),
                        &parent_target.hash,
                        Some(row),
                    )
                    .await?;
                    let data = String::from_utf8_lossy(&data);
                    let line = PorcelainLine::read(&mut data.split_terminator('\n'))?;
                    let mut view = details(directory, &line).await?;
                    let source =
                        preview_excerpt(line.source.strip_suffix('\r').unwrap_or(line.source));
                    view.text = format!("{prefix}Line {}: {source}\n\n{}", row + 1, view.text);
                    return Ok(Output::FullBlame(view, true));
                }
                "No unambiguous corresponding line in the first parent"
            }
            Ok(_) => "The file cannot be compared as UTF-8 text",
            Err(_) => "The file is unavailable in the first parent",
        }
    } else {
        "No source line selected"
    };
    let message = commit_message(directory, &parent_target.hash).await?;
    Ok(Output::FullBlame(
        FullBlame {
            text: format!("{prefix}{message}\n\n{note}"),
            target: Some(parent_target),
        },
        true,
    ))
}

async fn against_live(baseline: Vec<u8>, live: String) -> Result<LineMap, String> {
    if !is_utf8_text(&baseline) || live.contains('\0') {
        return Err("Git blame requires UTF-8 text".into());
    }
    if baseline == live.as_bytes() {
        return Ok(LineMap::default());
    }
    let patch = compare(baseline, move |_| Ok(live.into_bytes()), "--unified=0").await?;
    LineMap::parse(&patch)
}

fn is_utf8_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

async fn head_blob(directory: &Path, name: &OsStr) -> Result<(String, Vec<u8>), String> {
    let head = revision(directory, "HEAD").await?;
    let mut spec = OsString::from(format!("{head}:./"));
    spec.push(name);
    let bytes = checked_git(
        directory,
        &[OsStr::new("cat-file"), OsStr::new("blob"), &spec],
        None,
        SOURCE_LIMIT,
    )
    .await
    .map_err(|error| format!("cannot read this path at HEAD: {error}"))?;
    Ok((head, bytes))
}

async fn revision(directory: &Path, rev: &str) -> Result<String, String> {
    let result = checked_git(directory, &["rev-parse", "--verify", rev], None, 1024).await?;
    let hash = std::str::from_utf8(&result)
        .map_err(|_| "invalid Git commit ID")?
        .trim_end();
    if !commit_id(hash) {
        return Err("invalid Git commit ID".into());
    }
    Ok(hash.into())
}

async fn porcelain(
    directory: &Path,
    name: &OsStr,
    oid: &str,
    row: Option<usize>,
) -> Result<Vec<u8>, String> {
    // Explicit revisions avoid --contents and working-tree conversion filters.
    let mut args = vec![
        "-c",
        "core.quotePath=true",
        "blame",
        "--no-textconv",
        "--encoding=UTF-8",
        "--line-porcelain",
    ];
    let line;
    if let Some(row) = row {
        let n = row + 1;
        line = format!("{n},{n}");
        args.extend(["-L", &line]);
    }
    args.extend([oid, "--"]);
    let args = args
        .into_iter()
        .map(OsStr::new)
        .chain([name])
        .collect::<Vec<_>>();
    let limit = if row.is_some() {
        SOURCE_LIMIT + 16 * 1024
    } else {
        FILE_BLAME_BYTES
    };
    checked_git(directory, &args, None, limit).await
}

struct PorcelainLine<'a> {
    hash: &'a str,
    original_row: usize,
    final_row: usize,
    filename: &'a str,
    source: &'a str,
    author: Option<&'a str>,
    summary: Option<&'a str>,
    previous: Option<&'a str>,
}

impl<'a> PorcelainLine<'a> {
    fn read(lines: &mut impl Iterator<Item = &'a str>) -> Result<Self, String> {
        let mut header = lines.next().ok_or("empty blame result")?.split_whitespace();
        let hash = header
            .next()
            .filter(|hash| commit_id(hash))
            .ok_or("invalid blamed commit")?;
        let mut row = || {
            header
                .next()
                .and_then(|item| item.parse::<usize>().ok())
                .and_then(|line| line.checked_sub(1))
                .ok_or("invalid blamed line number")
        };
        let (original_row, final_row) = (row()?, row()?);
        let (mut author, mut summary, mut filename, mut previous) = (None, None, None, None);
        for line in lines {
            if let Some(source) = line.strip_prefix('\t') {
                return Ok(Self {
                    hash,
                    original_row,
                    final_row,
                    source,
                    author,
                    summary,
                    filename: filename.ok_or("missing blame filename")?,
                    previous,
                });
            }
            if let Some(value) = line.strip_prefix("author ") {
                author = Some(value);
            } else if let Some(value) = line.strip_prefix("summary ") {
                summary = Some(value);
            } else if let Some(value) = line.strip_prefix("filename ") {
                filename = Some(value);
            } else if let Some(value) = line.strip_prefix("previous ") {
                previous = Some(value);
            }
        }
        Err("truncated Git blame record".into())
    }

    fn target(&self) -> BlameTarget {
        BlameTarget {
            hash: self.hash.into(),
            filename: self.filename.into(),
            row: Some(self.original_row),
            previous: self.previous.map(str::to_owned),
        }
    }

    fn author(&self) -> String {
        self.author
            .unwrap_or("Unknown author")
            .chars()
            .take(200)
            .collect()
    }
}

async fn details(directory: &Path, line: &PorcelainLine<'_>) -> Result<FullBlame, String> {
    let message = commit_message(directory, line.hash).await?;
    let mut text = format!("{} · {}\n{message}\n\n", line.hash, line.author());
    if let Some(previous) = line.previous {
        match historical_hunk(
            directory,
            (line.hash, line.filename),
            previous,
            line.original_row,
        )
        .await
        {
            Ok(hunk) => text.push_str(&hunk),
            Err(error) => text.push_str(&format!("Historical hunk unavailable: {error}")),
        }
    } else {
        text.push_str("No parent hunk available");
    }
    Ok(FullBlame {
        text,
        target: Some(line.target()),
    })
}

async fn commit_message(directory: &Path, hash: &str) -> Result<String, String> {
    let message = checked_git(
        directory,
        &[
            "show",
            "-s",
            "--no-notes",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%B",
            hash,
            "--",
        ],
        None,
        SOURCE_LIMIT,
    )
    .await?;
    Ok(preview_excerpt(
        String::from_utf8_lossy(&message).trim_end(),
    ))
}

#[derive(Default)]
struct LineMap(Vec<(Range<usize>, Range<usize>)>);

impl LineMap {
    fn parse(patch: &[u8]) -> Result<Self, String> {
        let mut spans = Vec::new();
        for hunk in patch
            .split(|&b| b == b'\n')
            .filter(|line| line.starts_with(b"@@ "))
        {
            let mut fields = hunk.split(|&b| b == b' ').skip(1);
            let old = fields
                .next()
                .and_then(|field| hunk_span(field, b"-"))
                .ok_or("invalid old hunk coordinates")?;
            let new = fields
                .next()
                .and_then(|field| hunk_span(field, b"+"))
                .ok_or("invalid new hunk coordinates")?;
            spans.push((old, new));
        }
        Ok(Self(spans))
    }

    fn to_parent(&self, row: usize, single_replacement: bool) -> Option<usize> {
        let passed = self.0.partition_point(|(_, new)| new.end <= row);
        if let Some((old, new)) = self.0.get(passed)
            && new.contains(&row)
        {
            return (single_replacement && old.len() == 1 && new.len() == 1).then_some(old.start);
        }
        let (old_end, new_end) = passed
            .checked_sub(1)
            .map_or((0, 0), |i| (self.0[i].0.end, self.0[i].1.end));
        old_end.checked_add(row.checked_sub(new_end)?)
    }
}

fn commit_id(hash: &str) -> bool {
    matches!(hash.len(), 40 | 64) && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn preview_excerpt(text: &str) -> String {
    const MAX_CHARS: usize = 8192;
    let Some((end, _)) = text.char_indices().nth(MAX_CHARS) else {
        return text.into();
    };
    format!("{}\n… truncated", &text[..end])
}

async fn historical_hunk(
    parent: &Path,
    current: (&str, &str),
    previous: &str,
    row: usize,
) -> Result<String, String> {
    let (old_hash, old_name) = previous.split_once(' ').ok_or("invalid blame parent")?;
    let old = historical_blob(parent, old_hash, old_name).await?;
    let new = historical_blob(parent, current.0, current.1).await?;
    let patch = compare(old, move |_| Ok(new), "--unified=0").await?;
    let mut matching = None;
    for (offset, line) in patch
        .split_inclusive(|&b| b == b'\n')
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some((start, line))
        })
    {
        if !line.starts_with(b"@@ ") {
            continue;
        }
        if let Some(start) = matching {
            return Ok(preview_excerpt(
                String::from_utf8_lossy(&patch[start..offset]).trim_end_matches('\n'),
            ));
        }
        if added_rows(line).is_some_and(|rows| rows.contains(&row)) {
            matching = Some(offset);
        }
    }
    matching
        .map(|start| {
            preview_excerpt(String::from_utf8_lossy(&patch[start..]).trim_end_matches('\n'))
        })
        .ok_or_else(|| "no parent diff hunk contains the blamed line".into())
}

async fn historical_blob(parent: &Path, hash: &str, filename: &str) -> Result<Vec<u8>, String> {
    if !commit_id(hash) {
        return Err("invalid blame commit".into());
    }
    let mut spec = OsString::from(format!("{hash}:"));
    let path = blame_path(filename).ok_or("invalid quoted blame path")?;
    spec.push(OsStr::from_bytes(&path));
    checked_git(
        parent,
        &[OsStr::new("cat-file"), OsStr::new("blob"), &spec],
        None,
        SOURCE_LIMIT,
    )
    .await
}

// Git's porcelain quotes special path bytes with C escapes, not UTF-8 escapes.
fn blame_path(path: &str) -> Option<Vec<u8>> {
    let Some(quoted) = path.strip_prefix('"') else {
        return Some(path.as_bytes().to_vec());
    };
    let mut bytes = quoted.strip_suffix('"')?.bytes();
    let mut path = Vec::new();
    while let Some(byte) = bytes.next() {
        path.push(if byte == b'\\' {
            match bytes.next()? {
                b'\\' => b'\\',
                b'"' => b'"',
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                first @ b'0'..=b'3' => {
                    let second = bytes.next()?.checked_sub(b'0').filter(|&b| b < 8)?;
                    let third = bytes.next()?.checked_sub(b'0').filter(|&b| b < 8)?;
                    (first - b'0') * 64 + second * 8 + third
                }
                _ => return None,
            }
        } else {
            byte
        });
    }
    Some(path)
}
