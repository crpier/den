//! Opt-in project layouts. Only local file identities and positions cross the session boundary.
use super::{Document, DocumentId, Layout, MAX_TABS, ParkedPane, Position, Tree, Workspace};
use crate::{
    project_path::checkout,
    state_file::{lock_state, open_regular},
    workspace::{
        SavedFilePosition,
        panes::{MAX_PANES, offset_at},
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

const VERSION: u32 = 1;
const MAX_STATE: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 64;
const MAX_TEXT: usize = 64 * 1024 * 1024;

/// The launch project, not the current buffer, determines which snapshot to replace.
pub struct ProjectWorkspace {
    root: PathBuf,
    directory: PathBuf,
    file: PathBuf,
    original: Option<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    files: BTreeMap<DocumentId, File>,
    tabs: Vec<Tab>,
}

#[derive(Serialize, Deserialize)]
struct File {
    relative: OsString,
    cursor: Cursor,
}

#[derive(Serialize, Deserialize)]
struct Tab {
    focused: bool,
    recent: Vec<DocumentId>,
    tree: Option<Tree<Window>>,
}

#[derive(Serialize, Deserialize)]
struct Window {
    focused: bool,
    file: DocumentId,
    cursor: Cursor,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    line: usize,
    column: usize,
}

impl Cursor {
    fn at(document: &Document, offset: usize) -> Self {
        let offset = offset.min(document.len());
        let line = document.line_of(offset);
        Self {
            line,
            column: offset - document.line_start(line),
        }
    }

    fn position(&self, document: &Document) -> Position {
        Position {
            cursor: offset_at(document, self.line, self.column),
            ..Position::default()
        }
    }
}

impl ProjectWorkspace {
    /// A corrupt or newer snapshot must not be overwritten on quit.
    pub fn open(
        launch: &Path,
        state: &Path,
        positions: Vec<SavedFilePosition>,
    ) -> (Workspace, Option<Self>) {
        let mut workspace = Workspace::new(Document::from_text(""));
        workspace.restore_file_positions(positions);
        match Self::load(launch, state, &mut workspace) {
            Ok(store) => (workspace, Some(store)),
            Err(error) => {
                workspace.message = format!("Cannot restore workspace: {error}");
                (workspace, None)
            }
        }
    }

    fn load(launch: &Path, state: &Path, workspace: &mut Workspace) -> io::Result<Self> {
        let launch = launch.canonicalize()?;
        let root = checkout(&launch).unwrap_or(launch);
        let directory = state.join("workspaces");
        let key = Sha256::digest(root.as_os_str().as_encoded_bytes());
        let file = directory.join(format!("{key:x}.json"));
        let original = read_snapshot(&file)?;
        if let Some(bytes) = &original {
            let snapshot: Snapshot = serde_json::from_slice(bytes)?;
            snapshot.validate()?;
            snapshot.restore(workspace, &root, &state.join("undo"));
        }
        Ok(Self {
            root,
            directory,
            file,
            original,
        })
    }

    pub fn save(self, workspace: &Workspace) -> io::Result<()> {
        let snapshot = Snapshot::capture(workspace, &self.root)?;
        snapshot.validate()?;
        let bytes = serde_json::to_vec(&snapshot)?;
        if bytes.len() > MAX_STATE {
            return Err(io::Error::other("workspace exceeds 2 MiB"));
        }
        let _lock = lock_state(&self.directory, "write.lock")?;
        if read_snapshot(&self.file)? != self.original {
            return Err(io::Error::other("another session changed this workspace"));
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.directory)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(self.file)?;
        Ok(())
    }
}

fn read_snapshot(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match open_regular(OpenOptions::new().read(true), path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_STATE {
        return Err(io::Error::other("workspace exceeds 2 MiB"));
    }
    Ok(Some(bytes))
}

impl File {
    fn reopen(&self, root: &Path, history: &Path, remaining: &mut usize) -> io::Result<Document> {
        let path = root.join(&self.relative);
        // Reject replacement symlinks, special files and missing paths. In particular,
        // ordinary :edit would turn a missing file into a new, writable buffer.
        if path.canonicalize()? != path {
            return Err(io::Error::other("path changed"));
        }
        let file = open_regular(OpenOptions::new().read(true), &path)?;
        if file.metadata()?.len() > *remaining as u64 {
            return Err(io::Error::other("file exceeds workspace budget"));
        }
        let mut text = String::new();
        file.take(*remaining as u64 + 1).read_to_string(&mut text)?;
        if text.len() > *remaining {
            return Err(io::Error::other("file exceeds workspace budget"));
        }
        *remaining -= text.len();
        Ok(Document::from_file_snapshot(path, text, Some(history)))
    }
}

impl Snapshot {
    fn capture(workspace: &Workspace, root: &Path) -> io::Result<Self> {
        let panes = &workspace.panes;
        let mut files = BTreeMap::new();
        for (id, document) in workspace.open_documents() {
            let Some(relative) = document
                .path()
                .and_then(|path| path.strip_prefix(root).ok())
            else {
                continue;
            };
            if !document.has_saved_content() {
                continue;
            }
            if files.len() == MAX_FILES {
                return Err(io::Error::other("workspace exceeds 64 files"));
            }
            let cursor = panes
                .documents
                .get(&id)
                .map_or(workspace.view.cursor, |slot| slot.position.cursor);
            files.insert(
                id,
                File {
                    relative: relative.as_os_str().to_owned(),
                    cursor: Cursor::at(document, cursor),
                },
            );
        }
        let mut tabs = Vec::new();
        for id in panes.tabs.ordered_ids() {
            let (tree, active, recent) = panes
                .tabs
                .parked
                .get(&id)
                .map_or((&panes.tree, panes.active, &panes.recent), |tab| {
                    (&tab.tree, tab.active, &tab.recent)
                });
            let recent: Vec<_> = recent
                .iter()
                .copied()
                .filter(|id| files.contains_key(id))
                .collect();
            if recent.is_empty() {
                continue;
            }
            let tree = tree.filter_map(&mut |&pane| {
                let file = workspace.pane_document_id(pane)?;
                if !recent.contains(&file) {
                    return None;
                }
                let cursor = panes
                    .views
                    .get(&pane)
                    .map_or(workspace.view.cursor, |view| view.view.cursor);
                Some(Window {
                    focused: pane == active,
                    file,
                    cursor: Cursor::at(workspace.document_by_id(file)?, cursor),
                })
            });
            tabs.push(Tab {
                focused: id == panes.tabs.active,
                recent,
                tree,
            });
        }
        Ok(Self {
            version: VERSION,
            files,
            tabs,
        })
    }

    fn validate(&self) -> io::Result<()> {
        let mut paths = BTreeSet::new();
        if self.version != VERSION
            || self.files.len() > MAX_FILES
            || self.tabs.len() > MAX_TABS
            || self.files.values().any(|file| {
                let path = Path::new(&file.relative);
                !paths.insert(path)
                    || path.as_os_str().is_empty()
                    || path.as_os_str().as_encoded_bytes().len() > 4096
                    || !path.components().all(|c| matches!(c, Component::Normal(_)))
            })
            || self.tabs.iter().any(|tab| {
                let mut seen = BTreeSet::new();
                tab.recent.len() > MAX_FILES
                    || tab
                        .recent
                        .iter()
                        .any(|id| !self.files.contains_key(id) || !seen.insert(id))
                    || tab
                        .tree
                        .as_ref()
                        .is_some_and(|tree| tree.count() > MAX_PANES)
            })
        {
            return Err(io::Error::other("invalid or unsupported workspace"));
        }
        Ok(())
    }

    fn restore(self, workspace: &mut Workspace, root: &Path, history: &Path) {
        let mut loaded = BTreeMap::new();
        let mut skipped = Vec::new();
        let mut remaining = MAX_TEXT;
        for (old, file) in self.files {
            if !self.tabs.iter().any(|tab| tab.recent.contains(&old)) {
                continue;
            }
            let document = match file.reopen(root, history, &mut remaining) {
                Ok(document) => document,
                Err(error) => {
                    let path = file.relative.to_string_lossy();
                    let reason = match error.kind() {
                        io::ErrorKind::NotFound => "missing",
                        io::ErrorKind::PermissionDenied => "permission denied",
                        _ => "unavailable",
                    };
                    skipped.push(format!("{} ({reason})", path.escape_debug()));
                    continue;
                }
            };
            let position = file.cursor.position(&document);
            let (id, warning) = workspace.register_open_document(document, false);
            if let Some(warning) = warning {
                workspace.message = warning;
            }
            if let Some(slot) = workspace.panes.documents.get_mut(&id) {
                slot.position = position;
            }
            loaded.insert(old, id);
        }
        let mut focus = None;
        for tab in self.tabs {
            let focused = tab.focused;
            if let Some(layout) = tab.restore(workspace, &loaded) {
                let tabs = &mut workspace.panes.tabs;
                tabs.next += 1;
                tabs.parked.insert(tabs.next, layout);
                if focused || focus.is_none() {
                    focus = Some(tabs.next);
                }
            }
        }
        if let Some(id) = focus {
            // Switching installs the chosen layout through the ordinary tab path.
            // The only old tab is the empty startup scratch, never a user's tab.
            let scratch = workspace.panes.document;
            let pane = workspace.panes.active;
            let placeholder = workspace.panes.tabs.active;
            workspace.activate_tab(id);
            workspace.panes.tabs.parked.remove(&placeholder);
            workspace.panes.views.remove(&pane);
            workspace.panes.documents.remove(&scratch);
            workspace.panes.startup_scratch = None;
        }
        if !skipped.is_empty() {
            workspace.message = format!(
                "Workspace skipped {}: {}",
                skipped.len(),
                skipped.join(", ")
            );
        }
    }
}

impl Tab {
    fn restore(
        self,
        workspace: &mut Workspace,
        loaded: &BTreeMap<DocumentId, DocumentId>,
    ) -> Option<Layout> {
        let recent: Vec<_> = self
            .recent
            .iter()
            .filter_map(|id| loaded.get(id).copied())
            .collect();
        let fallback = *recent.last()?;
        let panes = &mut workspace.panes;
        let mut active = None;
        let mut add = |document, position: Position, focused| {
            let pane = panes.next_pane;
            panes.next_pane += 1;
            panes.views.insert(
                pane,
                ParkedPane {
                    document,
                    view: position.into(),
                },
            );
            if focused || active.is_none() {
                active = Some(pane);
            }
            pane
        };
        let tree = self
            .tree
            .and_then(|tree| {
                tree.filter_map(&mut |window| {
                    let id = *loaded.get(&window.file)?;
                    if !recent.contains(&id) {
                        return None;
                    }
                    let position = window.cursor.position(&panes.documents.get(&id)?.document);
                    Some(add(id, position, window.focused))
                })
            })
            .unwrap_or_else(|| {
                Tree::Leaf(add(fallback, panes.documents[&fallback].position, true))
            });
        Some(Layout {
            tree,
            active: active?,
            previous: None,
            recent,
            bottom_terminal: None,
            quickfix: Default::default(),
            quickfix_view: Default::default(),
            explorer_left: None,
        })
    }
}
