//! Passive, tab-local reveal. The followed row is not an editing caret.
use super::{
    Document, DocumentId, DocumentView, Explorer, ExplorerRequest, Job, MAX_DEPTH, Workspace,
};
use std::path::{Path, PathBuf};

pub(super) struct Followed {
    path: PathBuf,
    row: Option<usize>,
}

pub(super) struct Pending {
    explorer: DocumentId,
    path: PathBuf,
    canceled: bool,
}

impl Explorer {
    fn row_for(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|entry| entry.path == path)
    }

    pub(super) fn followed_line(&self) -> Option<usize> {
        self.followed.as_ref()?.row
    }
}

impl Workspace {
    /// Update visible highlights and take at most one asynchronous reveal.
    pub fn next_explorer_follow(&mut self) -> Option<ExplorerRequest> {
        let path = self.document.path()?;
        if self.panes.explorers.items.is_empty() {
            return None;
        }
        let can_scan = self.panes.explorers.following.is_none()
            && self.panes.explorers.scan.is_none()
            && self.panes.explorers.applying.is_none();
        let mut request = None;
        for (pane, _) in self.panes.areas() {
            let Some(parked) = self.panes.views.get(&pane) else {
                continue;
            };
            let id = parked.document;
            let Some(explorer) = self.panes.explorers.items.get_mut(&id) else {
                continue;
            };
            if explorer
                .followed
                .as_ref()
                .is_some_and(|follow| follow.path == path)
            {
                continue;
            }
            if !path.starts_with(&explorer.root) {
                explorer.followed = None;
                continue;
            }
            let row = explorer.row_for(path);
            if row.is_some() {
                explorer.followed = Some(Followed {
                    path: path.to_owned(),
                    row,
                });
                continue;
            }
            explorer.followed = None;
            if !can_scan || request.is_some() || self.panes.documents[&id].document.is_dirty() {
                continue;
            }
            let parents: Vec<_> = path
                .ancestors()
                .skip(1)
                .take_while(|dir| *dir != explorer.root)
                .take(MAX_DEPTH + 1)
                .collect();
            if parents.len() > MAX_DEPTH
                || explorer.git.ignores(path)
                || parents.iter().any(|dir| explorer.git.ignores(dir))
            {
                explorer.followed = Some(Followed {
                    path: path.to_owned(),
                    row: None,
                });
                continue;
            }
            let mut expanded = explorer.expanded.clone();
            expanded.extend(parents.into_iter().map(Path::to_path_buf));
            self.panes.explorers.following = Some(Pending {
                explorer: id,
                path: path.to_owned(),
                canceled: false,
            });
            request = Some(ExplorerRequest(Job::Follow {
                root: explorer.root.clone(),
                expanded,
            }));
        }
        request
    }

    pub(super) fn cancel_explorer_follow(&mut self) {
        if let Some(pending) = &mut self.panes.explorers.following {
            pending.canceled = true;
        }
    }

    pub(super) fn finish_explorer_follow(&mut self, next: Option<Explorer>) {
        let Some(Pending {
            explorer: id,
            path,
            canceled: false,
        }) = self.panes.explorers.following.take()
        else {
            return;
        };
        if self.document.path() != Some(&path)
            || !self
                .panes
                .areas()
                .iter()
                .any(|(pane, _)| self.pane_document_id(*pane) == Some(id))
        {
            return;
        }
        let Some(parked) = self.panes.documents.get_mut(&id) else {
            return;
        };
        if parked.document.is_dirty() {
            return;
        }
        let Some(old) = self.panes.explorers.items.get_mut(&id) else {
            return;
        };
        let Some((mut next, row)) =
            next.and_then(|next| next.row_for(&path).map(|row| (next, row)))
        else {
            old.followed = Some(Followed { path, row: None });
            return;
        };
        let document = Document::from_text(&next.text());
        // Preserve the explorer's own caret by entry identity as new rows are inserted.
        for pane in self
            .panes
            .views
            .values_mut()
            .filter(|pane| pane.document == id)
        {
            let line = parked.document.line_of(pane.view.cursor);
            let column = pane.view.cursor - parked.document.line_start(line);
            let new_line = old.rows.get(line).and_then(|row| next.row_for(&row.path));
            let cursor = new_line.map_or_else(
                || document.line_start(row) + next.rows[row].prefix_len(),
                |line| (document.line_start(line) + column).min(document.line_end(line)),
            );
            pane.view = DocumentView {
                cursor,
                ..DocumentView::default()
            };
        }
        parked.document = document;
        next.followed = Some(Followed {
            path,
            row: Some(row),
        });
        *old = next;
    }

    pub(in crate::workspace::panes) fn explorer_follow_caret(
        &self,
        id: DocumentId,
    ) -> Option<usize> {
        let explorer = self.panes.explorers.items.get(&id)?;
        let line = explorer.followed_line()?;
        Some(self.document_by_id(id)?.line_start(line) + explorer.rows[line].prefix_len())
    }
}
