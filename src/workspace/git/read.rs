//! On-demand Git reads. These operations do not write Git or disk state.
mod link;
use super::{
    IndexEntry, SOURCE_LIMIT, Workspace, added_rows, changed_text, checked_git, compare, hunk_edit,
    hunk_span, index_blob, location,
};
use crate::{
    editing::selection::Selection,
    workspace::{Effect, Mode, PreviewContent, lookups::Origin},
};
use crop::Rope;
use std::{
    ffi::{OsStr, OsString},
    ops::{Range, RangeInclusive},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
pub(super) struct State {
    serial: u64,
    pending: Option<(u64, Origin, Option<Selection>)>,
}

pub struct GitRead {
    id: u64,
    path: PathBuf,
    text: Rope,
    kind: Kind,
}

enum Kind {
    CopyLink(Option<RangeInclusive<usize>>),
    Blame { row: usize, full: bool },
    Reset { index: IndexEntry, hunk: Vec<u8> },
    ResetAll(IndexEntry),
}

pub struct GitReadResult(u64, Result<Output, String>);

enum Output {
    Link(String),
    Blame { text: String, full: bool },
    Reset(Range<usize>, String, ResetScope),
}

enum ResetScope {
    Hunk,
    All,
}

impl Workspace {
    pub(in crate::workspace) fn cancel_git_read(&mut self) {
        self.git.read.pending = None;
    }

    pub(in crate::workspace) fn copy_git_link(&mut self) -> Option<Effect> {
        if self.document.path().is_none() {
            self.message = "A GitHub link requires a named Git file buffer".into();
            return None;
        }
        let lines = if matches!(self.modal.mode(), Mode::Visual(_)) {
            let selection = self.view.selection?;
            if self.document.len() > SOURCE_LIMIT {
                self.message = "Visual GitHub links require a buffer up to 1 MiB".into();
                return None;
            }
            let first = self.document.line_of(selection.anchor);
            let last = self.cursor_line();
            Some(first.min(last)..=first.max(last))
        } else {
            None
        };
        self.git_read(Kind::CopyLink(lines))
    }

    pub(in crate::workspace) fn blame_git_line(&mut self, full: bool) -> Option<Effect> {
        if self.document.len() > SOURCE_LIMIT || self.document.path().is_none() {
            self.message = "Git blame requires a named buffer up to 1 MiB".into();
            return None;
        }
        let row = self.cursor_line();
        if self.document.line_start(row) == self.document.len() {
            self.message = "No content on this line to blame".into();
            return None;
        }
        self.git_read(Kind::Blame { row, full })
    }

    pub(in crate::workspace) fn reset_git_hunk(&mut self) -> Option<Effect> {
        if !self.can_reset_git_hunks() {
            return None;
        }
        let Some((changes, hunk)) = self.git_hunk() else {
            self.message = "No Git hunk on this line".into();
            return None;
        };
        self.git_read(Kind::Reset {
            index: changes.index.clone(),
            hunk: changes.patch[hunk.patch.clone()].to_vec(),
        })
    }

    pub(in crate::workspace) fn reset_all_git_hunks(&mut self) -> Option<Effect> {
        if !self.can_reset_git_hunks() {
            return None;
        }
        let Some(changes) = self
            .git_changes(self.active_document_id())
            .filter(|changes| !changes.hunks.is_empty())
        else {
            self.message = "No Git hunks in this buffer".into();
            return None;
        };
        self.git_read(Kind::ResetAll(changes.index.clone()))
    }

    fn can_reset_git_hunks(&mut self) -> bool {
        if self.git.staging.is_some() || self.saving || self.switching_branch {
            self.message = "Wait for the save or Git operation before resetting hunks".into();
            return false;
        }
        true
    }

    fn git_read(&mut self, kind: Kind) -> Option<Effect> {
        let path = self.document.path()?.to_owned();
        let origin = self.lookup_origin();
        self.git.read.serial = self.git.read.serial.wrapping_add(1);
        let id = self.git.read.serial;
        let visual = matches!(&kind, Kind::CopyLink(Some(_)))
            .then_some(self.view.selection)
            .flatten();
        self.git.read.pending = Some((id, origin, visual));
        Some(Effect::GitRead(GitRead {
            id,
            path,
            text: self.document.snapshot(),
            kind,
        }))
    }

    pub fn finish_git_read(&mut self, GitReadResult(id, result): GitReadResult) -> Option<Effect> {
        let visual = match self.modal.mode() {
            Mode::Normal => None,
            Mode::Visual(_) => Some(self.view.selection?),
            _ => return None,
        };
        if self.git.read.pending != Some((id, self.lookup_origin(), visual)) {
            return None;
        }
        self.cancel_git_read();
        match result {
            Ok(Output::Link(url)) => return self.copy_to_clipboard(url),
            Ok(Output::Blame { text, full }) => self.show_preview(if full {
                PreviewContent::FullBlame(text)
            } else {
                PreviewContent::Blame(text)
            }),
            Ok(Output::Reset(range, text, scope)) => {
                let snapshot = self.document.snapshot();
                if !self.can_reset_git_hunks() {
                    return None;
                }
                if !snapshot.is_grapheme_boundary(range.start)
                    || !snapshot.is_grapheme_boundary(range.end)
                {
                    self.message = "Cannot safely reset Git hunks".into();
                    return None;
                }
                let after = range.start;
                if self.apply_edits(crate::document::Transaction::replace(range, text), after)
                    && matches!(scope, ResetScope::All)
                {
                    self.message = "All unstaged buffer hunks reset (not saved)".into();
                }
            }
            Err(error) => self.message = format!("Git: {error}"),
        }
        None
    }
}

impl GitRead {
    pub async fn run(self) -> GitReadResult {
        let id = self.id;
        let result = tokio::time::timeout(Duration::from_secs(5), self.read())
            .await
            .unwrap_or_else(|_| Err("read timed out".into()));
        GitReadResult(id, result)
    }

    async fn read(self) -> Result<Output, String> {
        let (parent, name) = location(&self.path)?;
        match self.kind {
            Kind::CopyLink(lines) => {
                let selection = lines.map(|lines| (self.text.to_string(), lines));
                let selection = selection
                    .as_ref()
                    .map(|(text, lines)| (text.as_str(), lines.clone()));
                link::copy_link(parent, name, selection)
                    .await
                    .map(Output::Link)
            }
            Kind::Reset { index, hunk } => {
                let text = self.text.to_string();
                if index_blob(parent, name).await? != index {
                    return Err("index changed; try again".into());
                }
                let (range, bytes) =
                    hunk_edit(text.as_bytes(), &hunk, true).map_err(|e| e.to_string())?;
                let replacement =
                    String::from_utf8(bytes).map_err(|_| "index hunk is not UTF-8")?;
                Ok(Output::Reset(range, replacement, ResetScope::Hunk))
            }
            Kind::ResetAll(index) => {
                let text = self.text.to_string();
                if index_blob(parent, name).await? != index {
                    return Err("index changed; try again".into());
                }
                let baseline = checked_git(
                    parent,
                    &["cat-file", "blob", &index.oid],
                    None,
                    SOURCE_LIMIT,
                )
                .await?;
                let baseline = String::from_utf8(baseline).map_err(|_| "index is not UTF-8")?;
                if baseline.contains('\0') || text == baseline {
                    return Err("no text hunks to reset".into());
                }
                // Restoring the exact index image also preserves mixed line
                // endings and final-newline bytes without patch normalization.
                let (range, replacement) = changed_text(&text, &baseline);
                if index_blob(parent, name).await? != index {
                    return Err("index changed; try again".into());
                }
                Ok(Output::Reset(
                    range,
                    baseline[replacement].into(),
                    ResetScope::All,
                ))
            }
            Kind::Blame { row, full } => {
                let text = blame(parent, name, row, self.text.to_string(), full).await?;
                Ok(Output::Blame { text, full })
            }
        }
    }
}

async fn blame(
    parent: &Path,
    name: &OsStr,
    row: usize,
    text: String,
    full: bool,
) -> Result<String, String> {
    let head = checked_git(parent, &["rev-parse", "--verify", "HEAD"], None, 1024).await?;
    let oid = std::str::from_utf8(&head)
        .map_err(|_| "invalid HEAD")?
        .trim_end();
    if !commit_id(oid) {
        return Err("invalid HEAD".into());
    }
    let mut blob = OsString::from(format!("{oid}:./"));
    blob.push(name);
    let baseline = checked_git(
        parent,
        &[OsStr::new("cat-file"), OsStr::new("blob"), &blob],
        None,
        SOURCE_LIMIT,
    )
    .await
    .map_err(|error| format!("cannot read this path at HEAD: {error}"))?;
    // Use an explicit commit for git blame, not --contents (which can invoke
    // working-tree conversion filters). Map surviving snapshot rows to HEAD.
    let old_row = if baseline == text.as_bytes() {
        row
    } else {
        let patch = compare(baseline, move |_| Ok(text.into_bytes()), "--unified=0").await?;
        let Some(old_row) = committed_row(&patch, row)? else {
            return Ok("Uncommitted line".into());
        };
        old_row
    };
    let n = old_row + 1;
    let line = format!("{n},{n}");
    let args = [
        "-c",
        "core.quotePath=true",
        "blame",
        "--no-textconv",
        "--encoding=UTF-8",
        "--line-porcelain",
        "-L",
        &line,
        oid,
        "--",
    ]
    .map(OsStr::new);
    let args: Vec<_> = args.into_iter().chain([name]).collect();
    let result = checked_git(parent, &args, None, SOURCE_LIMIT + 16 * 1024).await?;
    let text = String::from_utf8_lossy(&result);
    let mut lines = text.lines();
    let mut header = lines
        .next()
        .ok_or("invalid blame result")?
        .split_whitespace();
    let hash = header
        .next()
        .filter(|hash| commit_id(hash))
        .ok_or("invalid blame result")?;
    let original_row = header
        .next()
        .and_then(|line| line.parse::<usize>().ok())
        .and_then(|line| line.checked_sub(1))
        .ok_or("invalid original blame line")?;
    let mut author = None;
    let mut summary = None;
    let mut filename = None;
    let mut previous = None;
    for line in lines.take_while(|line| !line.starts_with('\t')) {
        if let Some(value) = line.strip_prefix("author ") {
            author = Some(value);
        }
        if let Some(value) = line.strip_prefix("summary ") {
            summary = Some(value);
        } else if let Some(value) = line.strip_prefix("filename ") {
            filename = Some(value);
        } else if let Some(value) = line.strip_prefix("previous ") {
            previous = Some(value);
        }
    }
    let author: String = author
        .unwrap_or("Unknown author")
        .chars()
        .take(200)
        .collect();
    if full {
        let message = checked_git(
            parent,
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
        let message = String::from_utf8_lossy(&message);
        let mut preview = format!("{hash} · {author}\n{}", preview_excerpt(message.trim_end()));
        let historical = match (filename, previous) {
            (Some(filename), Some(previous)) => {
                historical_hunk(parent, (hash, filename), previous, original_row).await
            }
            (_, None) => Ok("No parent hunk available".into()),
            _ => Err("missing blame filename".into()),
        };
        preview.push_str("\n\n");
        match historical {
            Ok(hunk) => preview.push_str(&hunk),
            Err(error) => preview.push_str(&format!("Historical hunk unavailable: {error}")),
        }
        return Ok(preview);
    }
    let summary: String = summary
        .unwrap_or("No commit subject")
        .chars()
        .take(512)
        .collect();
    Ok(format!("{} · {author}\n{summary}", &hash[..8]))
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

fn committed_row(patch: &[u8], row: usize) -> Result<Option<usize>, String> {
    let (mut old_end, mut new_end) = (0usize, 0usize);
    for hunk in patch
        .split(|&b| b == b'\n')
        .filter(|line| line.starts_with(b"@@ "))
    {
        let mut fields = hunk.split(|&b| b == b' ').skip(1);
        let invalid = || "invalid hunk coordinates".to_string();
        let old = hunk_span(fields.next().ok_or_else(invalid)?, b"-").ok_or_else(invalid)?;
        let new = hunk_span(fields.next().ok_or_else(invalid)?, b"+").ok_or_else(invalid)?;
        if row < new.start {
            break;
        }
        if new.contains(&row) {
            return Ok(None);
        }
        (old_end, new_end) = (old.end, new.end);
    }
    Ok(Some(old_end + row - new_end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::Input;
    use std::{fs, path::Path, process::Command};

    fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["config", "core.autocrlf", "false"]);
        let path = repo.path().join("sub dir/bracket[1].txt");
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, "original\r\nunchanged\r\nlast").unwrap();
        git(repo.path(), &["add", "."]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=den@example.invalid",
                "commit",
                "-qm",
                "Initial fixture",
            ],
        );
        (repo, path)
    }

    fn github_fixture() -> (tempfile::TempDir, PathBuf) {
        let (repo, path) = fixture();
        let dir = repo.path();
        git(dir, &["branch", "-m", "work"]);
        git(
            dir,
            &["remote", "add", "fork", "git@github.com:someone/den.git"],
        );
        git(
            dir,
            &["update-ref", "refs/remotes/fork/review/topic", "HEAD"],
        );
        git(dir, &["branch", "--set-upstream-to=fork/review/topic"]);
        (repo, path)
    }

    fn copy_link_request(w: &mut Workspace) -> GitRead {
        keys(w, ":copylink");
        let Some(Effect::GitRead(request)) = w.handle(Input::Enter) else {
            panic!("missing copy link request: {}", w.message);
        };
        request
    }

    #[tokio::test]
    async fn copylink_uses_the_configured_github_upstream_and_visual_line_numbers() {
        let (_repo, path) = github_fixture();
        let mut w = Workspace::open(&path).unwrap();
        let base = "https://github.com/someone/den/blob/review/topic/sub%20dir/bracket%5B1%5D.txt";
        for (movement, suffix) in [("j", ""), ("V", "#L2"), ("Gvkk", "#L1-L3")] {
            keys(&mut w, movement);
            let request = copy_link_request(&mut w);
            let Some(Effect::Clipboard { copy: Some(link) }) =
                w.finish_git_read(request.run().await)
            else {
                panic!("missing clipboard effect: {}", w.message);
            };
            assert_eq!(link, format!("{base}{suffix}"));
            w.finish_clipboard(Ok(None));
            if !suffix.is_empty() {
                assert!(matches!(w.modal.mode(), Mode::Visual(_)));
                w.handle(Input::Escape);
            }
        }
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "original\r\nunchanged\r\nlast"
        );
    }

    #[tokio::test]
    async fn copylink_refuses_unsafe_or_stale_selections_but_allows_unrelated_edits() {
        let (_repo, path) = github_fixture();
        let mut w = Workspace::open(&path).unwrap();
        keys(&mut w, "ccupdated");
        w.handle(Input::Escape);
        keys(&mut w, "V");
        let request = copy_link_request(&mut w);
        assert!(w.finish_git_read(request.run().await).is_none());
        assert!(w.message.contains("selected lines do not match upstream"));
        w.handle(Input::Escape);
        keys(&mut w, "jV");
        let request = copy_link_request(&mut w);
        assert!(
            matches!(w.finish_git_read(request.run().await), Some(Effect::Clipboard { copy: Some(link) }) if link.ends_with("#L2"))
        );
        w.finish_clipboard(Ok(None));
        let stale = copy_link_request(&mut w).run().await;
        w.handle(Input::Escape);
        assert!(w.finish_git_read(stale).is_none());
        assert!(w.clipboard_request.is_none());
    }

    #[tokio::test]
    async fn copylink_never_guesses_an_upstream_or_links_a_file_missing_from_it() {
        let (repo, path) = github_fixture();
        let local = repo.path().join("local-only.txt");
        fs::write(&local, "not on GitHub\n").unwrap();
        let mut w = Workspace::open(&local).unwrap();
        let request = copy_link_request(&mut w);
        assert!(w.finish_git_read(request.run().await).is_none());
        assert!(w.message.contains("file is not present"), "{}", w.message);
        git(repo.path(), &["branch", "--unset-upstream"]);
        let mut w = Workspace::open(&path).unwrap();
        let request = copy_link_request(&mut w);
        assert!(w.finish_git_read(request.run().await).is_none());
        assert!(
            w.message.contains("no configured remote upstream"),
            "{}",
            w.message
        );
    }

    async fn refresh(w: &mut Workspace) {
        let request = w.git_refresh(w.git_snapshot().unwrap());
        w.finish_git_refresh(request.run().await);
    }

    fn request(w: &mut Workspace, key: char) -> GitRead {
        assert!(w.handle(Input::Char('g')).is_none());
        let Some(Effect::GitRead(request)) = w.handle(Input::Char(key)) else {
            panic!("missing Git read: {}", w.message);
        };
        request
    }

    fn keys(w: &mut Workspace, keys: &str) {
        for key in keys.chars() {
            w.handle(Input::Char(key));
        }
    }

    #[tokio::test]
    async fn hunk_object_selects_live_lines_but_never_a_deletion_anchor_or_stale_hunk() {
        let (_repo, path) = fixture();
        let saved = "original\r\nunchanged\r\nlast";
        let mut w = Workspace::open(&path).unwrap();
        keys(&mut w, "cc");
        w.handle(Input::Paste("replaced\r\nnew line".into()));
        w.handle(Input::Escape);
        let edited = w.document.snapshot().to_string();
        refresh(&mut w).await;
        keys(&mut w, "vih");
        assert_eq!(
            w.modal.mode(),
            Mode::Visual(crate::workspace::SelectionKind::Linewise)
        );
        keys(&mut w, "d");
        assert_eq!(w.document.snapshot().to_string(), "unchanged\r\nlast");
        keys(&mut w, "u");
        assert_eq!(w.document.snapshot().to_string(), edited);
        // Undo moved the document revision; do not use the pre-edit hunk.
        keys(&mut w, "dih");
        assert_eq!(w.document.snapshot().to_string(), edited);
        refresh(&mut w).await;
        keys(&mut w, "dih");
        assert_eq!(w.document.snapshot().to_string(), "unchanged\r\nlast");
        refresh(&mut w).await;
        keys(&mut w, "dih");
        assert_eq!(w.document.snapshot().to_string(), "unchanged\r\nlast");
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    }

    #[tokio::test]
    async fn full_blame_shows_the_commit_body_and_only_the_hunk_for_the_line() {
        let (repo, path) = fixture();
        let renamed = path.with_file_name("bracket[é]\t.txt");
        fs::rename(&path, &renamed).unwrap();
        let base = format!("original\r\n{}last", "unchanged\r\n".repeat(12));
        fs::write(&renamed, &base).unwrap();
        git(repo.path(), &["add", "-A"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=den@example.invalid",
                "commit",
                "-qm",
                "Prepare fixture",
            ],
        );
        let saved = base
            .replace("original", "replacement")
            .replace("last", "separate hunk");
        fs::write(&renamed, &saved).unwrap();
        git(repo.path(), &["add", "-A"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=den@example.invalid",
                "commit",
                "-qm",
                "Change fixture",
                "-m",
                "Full commit body",
            ],
        );
        let mut w = Workspace::open(&renamed).unwrap();
        let read = request(&mut w, 'L');
        w.finish_git_read(read.run().await);
        let Some(PreviewContent::FullBlame(text)) = w.preview().map(|p| &p.content) else {
            panic!("{}", w.message);
        };
        assert!(
            text.contains("Test Author\nChange fixture\n\nFull commit body"),
            "{text}"
        );
        assert!(
            text.contains("-original") && text.contains("+replacement"),
            "{text}"
        );
        assert!(!text.contains("separate hunk"), "{text}");
        keys(&mut w, "gL");
        assert!(w.preview().unwrap().cursor.focused);
        keys(&mut w, "q");
        let stale = request(&mut w, 'L');
        keys(&mut w, "j");
        w.finish_git_read(stale.run().await);
        assert!(w.preview().is_none());
        assert_eq!(fs::read_to_string(&renamed).unwrap(), saved);
    }

    #[tokio::test]
    async fn reset_selected_hunk_in_memory_preserves_disk_index_crlf_and_eof() {
        let (repo, path) = fixture();
        let saved = "changed\r\nunchanged\r\nlast changed";
        fs::write(&path, saved).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        refresh(&mut w).await;
        let reset = request(&mut w, ',');
        w.finish_git_read(reset.run().await);
        assert_eq!(
            w.document.snapshot().to_string(),
            "original\r\nunchanged\r\nlast changed"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        assert_eq!(
            git(repo.path(), &["show", ":sub dir/bracket[1].txt"]),
            b"original\r\nunchanged\r\nlast"
        );
        w.handle(Input::Char('u'));
        assert_eq!(w.document.snapshot().to_string(), saved);
        w.handle(Input::Char('G'));
        refresh(&mut w).await;
        let stale = request(&mut w, ',');
        w.handle(Input::Char('k'));
        w.finish_git_read(stale.run().await);
        assert_eq!(w.document.snapshot().to_string(), saved);
        w.handle(Input::Char('G'));
        let reset = request(&mut w, ',');
        w.finish_git_read(reset.run().await);
        assert_eq!(
            w.document.snapshot().to_string(),
            "changed\r\nunchanged\r\nlast"
        );
        w.handle(Input::Char('u'));
        refresh(&mut w).await;
        let stale_index = request(&mut w, ',');
        git(repo.path(), &["add", "."]);
        w.finish_git_read(stale_index.run().await);
        assert!(w.message.contains("index changed"));
        assert_eq!(w.document.snapshot().to_string(), saved);
    }

    fn reset_all(w: &mut Workspace) -> GitRead {
        let Some(Effect::GitRead(request)) = w.reset_all_git_hunks() else {
            panic!("{}", w.message);
        };
        request
    }

    #[tokio::test]
    async fn reset_all_restores_only_current_buffer_to_the_index_in_one_undo() {
        let (repo, path) = fixture();
        let indexed = "staged first\r\nunchanged\nlast";
        fs::write(&path, indexed).unwrap();
        git(repo.path(), &["add", "."]);
        let saved = "saved first\r\nunchanged\nlast changed\r\n";
        fs::write(&path, saved).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        w.handle(Input::Char('i'));
        w.handle(Input::Paste("unsaved ".into()));
        w.handle(Input::Escape);
        let dirty = format!("unsaved {saved}");
        assert_eq!(w.document.snapshot().to_string(), dirty);
        let other_path = repo.path().join("other.txt");
        fs::write(&other_path, "another buffer").unwrap();
        let mut open = |path: &Path| {
            let Some(Effect::Open(request)) = w.request_open(
                path.to_owned(),
                None,
                crate::workspace::panes::OpenIntent::Edit,
            ) else {
                panic!("{}", w.message);
            };
            w.finish_open(request.read(None));
            w.active_document_id()
        };
        let other = open(&other_path);
        open(&path);
        w.handle(Input::Char('j')); // No hunk at the caret.
        refresh(&mut w).await;
        let before = fs::read(repo.path().join(".git/index")).unwrap();
        let reset = reset_all(&mut w);
        w.finish_git_read(reset.run().await);
        assert_eq!(w.document.snapshot().to_string(), indexed);
        assert_eq!(w.message, "All unstaged buffer hunks reset (not saved)");
        assert_eq!(
            w.document_by_id(other).unwrap().snapshot().to_string(),
            "another buffer"
        );
        assert_eq!(fs::read(&path).unwrap(), saved.as_bytes());
        assert_eq!(fs::read(repo.path().join(".git/index")).unwrap(), before);
        w.handle(Input::Char('u'));
        assert_eq!(w.document.snapshot().to_string(), dirty);
        w.handle(Input::Char('u'));
        assert_eq!(w.document.snapshot().to_string(), saved);
    }

    #[tokio::test]
    async fn reset_all_rejects_a_stale_buffer_and_index() {
        let (repo, path) = fixture();
        let saved = "changed\r\nunchanged\r\nlast changed";
        fs::write(&path, saved).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        refresh(&mut w).await;
        let reset = reset_all(&mut w).run().await;
        w.handle(Input::Char('x'));
        let dirty = w.document.snapshot().to_string();
        w.finish_git_read(reset);
        assert_eq!(w.document.snapshot().to_string(), dirty);
        refresh(&mut w).await;
        let reset = reset_all(&mut w);
        git(repo.path(), &["add", "."]);
        w.finish_git_read(reset.run().await);
        assert!(w.message.contains("index changed"));
        assert_eq!(w.document.snapshot().to_string(), dirty);
        assert_eq!(fs::read(&path).unwrap(), saved.as_bytes());
    }

    #[tokio::test]
    async fn blame_handles_shifted_and_uncommitted_lines_without_reading_saved_text() {
        let (_repo, path) = fixture();
        let mut w = Workspace::open(&path).unwrap();
        w.handle(Input::Char('I'));
        w.handle(Input::Paste("added\n".to_string()));
        w.handle(Input::Escape);
        let at = w.view.cursor;
        let read = request(&mut w, 'l');
        w.finish_git_read(read.run().await);
        let Some(PreviewContent::Blame(text)) = w.preview().map(|p| &p.content) else {
            panic!("{}", w.message);
        };
        assert!(text.contains("Test Author") && text.contains("Initial fixture"));
        assert_eq!(w.view.cursor, at);
        w.handle(Input::Escape);
        w.handle(Input::Char('g'));
        w.handle(Input::Char('g'));
        let read = request(&mut w, 'l');
        w.finish_git_read(read.run().await);
        assert!(
            matches!(w.preview().map(|p| &p.content), Some(PreviewContent::Blame(text)) if text == "Uncommitted line")
        );
        let read = request(&mut w, 'L');
        w.finish_git_read(read.run().await);
        assert!(
            matches!(w.preview().map(|p| &p.content), Some(PreviewContent::FullBlame(text)) if text == "Uncommitted line")
        );
    }
}
