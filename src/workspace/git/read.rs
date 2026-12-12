//! On-demand Git reads. These operations do not write Git or disk state.
mod blame;
mod link;
use super::{
    IndexEntry, SOURCE_LIMIT, Workspace, changed_text, checked_git, hunk_edit, index_blob, location,
};
use crate::{
    editing::selection::Selection,
    workspace::{Effect, Mode, PreviewContent, lookups::Origin},
};
use blame::BlameTarget;
pub(crate) use blame::{BlameTable, FullBlame};
use crop::Rope;
use std::{
    ops::{Range, RangeInclusive},
    path::PathBuf,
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
    BlameFile { row: usize },
    BlameParent(BlameTarget),
    Reset { index: IndexEntry, hunk: Vec<u8> },
    ResetAll(IndexEntry),
}

pub struct GitReadResult(u64, Result<Output, String>);

enum Output {
    Link(String),
    Blame(String),
    FullBlame(FullBlame, bool),
    BlameFile(BlameTable, usize),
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

    pub(in crate::workspace) fn blame_git_file(&mut self) -> Option<Effect> {
        if self.modal.mode() != Mode::Normal {
            return None;
        }
        if self.document.path().is_none() || self.document.len() > SOURCE_LIMIT {
            self.message = "Git blame requires a named buffer up to 1 MiB".into();
            return None;
        }
        self.git_read(Kind::BlameFile {
            row: self.cursor_line(),
        })
    }

    pub(in crate::workspace) fn blame_preview_active(&self) -> bool {
        self.preview().is_some_and(|preview| {
            matches!(
                preview.content,
                PreviewContent::FullBlame(_) | PreviewContent::BlameFile(_)
            )
        })
    }

    pub(in crate::workspace) fn blame_git_parent(&mut self) -> Option<Effect> {
        let preview = self.preview()?;
        let target = match &preview.content {
            PreviewContent::FullBlame(blame) => blame.target.as_ref(),
            PreviewContent::BlameFile(table) => table
                .rows
                .get(preview.cursor.row().min(table.rows.len().saturating_sub(1)))?
                .target
                .as_ref(),
            _ => return None,
        };
        let Some(target) = target.cloned() else {
            self.message = "An uncommitted line has no parent commit".into();
            return None;
        };
        self.git_read(Kind::BlameParent(target))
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
        if self.git.staging.is_some() || self.active_buffer().saving || self.switching_branch {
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
        use crate::workspace::InputOwner;
        let owner = self.input_owner();
        if !owner.uses_window_modal() && owner != InputOwner::Preview {
            return None;
        }
        match result {
            Ok(Output::Link(url)) => return self.copy_to_clipboard(url),
            Ok(Output::Blame(text)) => self.show_preview(PreviewContent::Blame(text)),
            Ok(Output::FullBlame(blame, focused)) => {
                self.show_preview(PreviewContent::FullBlame(blame));
                if focused {
                    self.focus_preview_row(0);
                }
            }
            Ok(Output::BlameFile(table, row)) => {
                self.show_preview(PreviewContent::BlameFile(table));
                self.focus_preview_row(row);
            }
            Ok(Output::Reset(range, text, scope)) => {
                let snapshot = self.document.snapshot();
                if owner != InputOwner::Editor || !self.can_reset_git_hunks() {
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
            Kind::Blame { row, full } => blame::line(parent, name, &self.text, row, full).await,
            Kind::BlameFile { row } => blame::file(parent, name, &self.text, row).await,
            Kind::BlameParent(target) => blame::first_parent(parent, target).await,
        }
    }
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
        let request = w.git_refresh(w.git_snapshot().unwrap()).unwrap();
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
    async fn file_blame_follows_the_selected_line_to_its_first_parent_without_editing() {
        let (repo, original) = fixture();
        let commit = |subject| {
            git(repo.path(), &["add", "--all"]);
            git(
                repo.path(),
                &[
                    "-c",
                    "user.name=Test Author",
                    "-c",
                    "user.email=den@example.invalid",
                    "commit",
                    "-qm",
                    subject,
                ],
            );
        };
        let base = format!(
            "base line\r\n{}last",
            "long unchanged context\r\n".repeat(10)
        );
        fs::write(&original, &base).unwrap();
        commit("Previous content");
        let previous = String::from_utf8(git(repo.path(), &["rev-parse", "HEAD"])).unwrap();
        let renamed = original.with_file_name("renamed [é]\t.txt");
        fs::rename(&original, &renamed).unwrap();
        let changed = base.replace("base line", "new line");
        fs::write(&renamed, &changed).unwrap();
        commit("Change and rename");

        let mut w = Workspace::open(&renamed).unwrap();
        keys(&mut w, "Ounsaved");
        w.handle(Input::Escape);
        keys(&mut w, ":blame");
        let Some(Effect::GitRead(read)) = w.handle(Input::Enter) else {
            panic!("expected a file blame request: {}", w.message);
        };
        w.finish_git_read(read.run().await);
        let Some(PreviewContent::BlameFile(table)) = w.preview().map(|p| &p.content) else {
            panic!("expected file blame: {}", w.message);
        };
        assert_eq!(table.rows[0].author, "Uncommitted");
        assert_eq!(table.rows[1].text, "new line");
        assert_eq!(table.rows[1].author, "Test Author");
        assert!(w.handle(Input::Char('~')).is_none());
        assert!(w.message.contains("uncommitted"));
        w.handle(Input::Char('j'));
        let Some(Effect::GitRead(parent)) = w.handle(Input::Char('~')) else {
            panic!("expected a parent request: {}", w.message);
        };
        w.finish_git_read(parent.run().await);
        let Some(PreviewContent::FullBlame(detail)) = w.preview().map(|p| &p.content) else {
            panic!("expected parent blame: {}", w.message);
        };
        assert!(
            detail
                .text
                .contains(&format!("First parent · {}", previous.trim())),
            "{}",
            detail.text
        );
        assert!(
            detail.text.contains("Previous content") && detail.text.contains("+base line"),
            "{}",
            detail.text
        );
        assert!(w.preview().unwrap().cursor.focused);

        let Some(Effect::GitRead(stale)) = w.handle(Input::Char('~')) else {
            panic!("expected an older parent request");
        };
        w.handle(Input::Char('q'));
        w.finish_git_read(stale.run().await);
        assert!(w.preview().is_none());
        assert_eq!(w.cursor_line(), 0);
        assert!(w.document.snapshot().to_string().starts_with("unsaved"));
        assert_eq!(fs::read_to_string(renamed).unwrap(), changed);
    }

    #[tokio::test]
    async fn first_parent_still_shows_its_commit_when_a_line_was_inserted() {
        let (repo, path) = fixture();
        fs::write(&path, "inserted\r\noriginal\r\nunchanged\r\nlast").unwrap();
        git(repo.path(), &["add", "--all"]);
        git(
            repo.path(),
            &[
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=den@example.invalid",
                "commit",
                "-qm",
                "Insert a line",
            ],
        );
        let mut w = Workspace::open(&path).unwrap();
        let request = request(&mut w, 'L');
        w.finish_git_read(request.run().await);
        let Some(Effect::GitRead(parent)) = w.handle(Input::Char('~')) else {
            panic!("expected a first-parent request from gL");
        };
        w.finish_git_read(parent.run().await);
        let Some(PreviewContent::FullBlame(detail)) = w.preview().map(|p| &p.content) else {
            panic!("expected parent details: {}", w.message);
        };
        assert!(detail.text.contains("Initial fixture"));
        assert!(detail.text.contains("No unambiguous corresponding line"));
        let Some(Effect::GitRead(root)) = w.handle(Input::Char('~')) else {
            panic!("expected a request to check for a parent");
        };
        w.finish_git_read(root.run().await);
        assert!(w.message.contains("no first parent"));
        assert!(
            w.preview().is_some(),
            "keep the current commit view at the root"
        );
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
        let Some(PreviewContent::FullBlame(blame)) = w.preview().map(|p| &p.content) else {
            panic!("{}", w.message);
        };
        let text = &blame.text;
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
            matches!(w.preview().map(|p| &p.content), Some(PreviewContent::FullBlame(blame)) if blame.text == "Uncommitted line")
        );
    }
}
