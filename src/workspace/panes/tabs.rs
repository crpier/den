//! Switch whole window layouts without moving or duplicating their buffers.
use super::{
    BottomTerminal, Document, DocumentId, DocumentView, Effect, OpenIntent, PaneId, ParkedDocument,
    ParkedPane, Position, Tree, Workspace, buffer_label,
};
use crate::editing::Input;
use std::{collections::BTreeMap, mem, path::PathBuf};

const MAX_TABS: usize = 64;
type TabId = usize;

struct Layout {
    tree: Tree,
    active: PaneId,
    previous: Option<PaneId>,
    recent: Vec<DocumentId>,
    bottom_terminal: Option<BottomTerminal>,
    quickfix: super::super::picker::Quickfix,
    quickfix_view: super::quickfix::QuickfixView,
    explorer_left: Option<PaneId>,
}

#[derive(Default)]
pub(super) struct Tabs {
    // The active layout lives in Panes. These entries own only the other layouts;
    // window views and buffer contents are indexed separately by their stable IDs.
    active: TabId,
    next: TabId,
    parked: BTreeMap<TabId, Layout>,
    pub(super) closing: Option<CloseTab>,
}

impl Tabs {
    pub(super) fn open_elsewhere(&self, id: DocumentId) -> bool {
        self.parked.values().any(|tab| tab.recent.contains(&id))
    }

    fn ordered_ids(&self) -> impl Iterator<Item = TabId> + '_ {
        self.parked
            .range(..self.active)
            .map(|(&id, _)| id)
            .chain(std::iter::once(self.active))
            .chain(self.parked.range(self.active..).map(|(&id, _)| id))
    }
}

pub(super) struct CloseTab {
    target: DocumentId,
    saving_revision: Option<u64>,
    // Do not discard anything until every exclusive dirty buffer is authorized.
    discard: BTreeMap<DocumentId, u64>,
}

impl Workspace {
    pub fn tab_count(&self) -> usize {
        self.panes.tabs.parked.len() + 1
    }

    pub(crate) fn tab_labels(&self) -> impl Iterator<Item = (usize, DocumentId, bool, bool)> + '_ {
        let tabs = &self.panes.tabs;
        tabs.ordered_ids().enumerate().filter_map(|(index, id)| {
            let (pane, buffers) = tabs
                .parked
                .get(&id)
                .map_or((self.panes.active, &self.panes.recent), |tab| {
                    (tab.active, &tab.recent)
                });
            let dirty = buffers
                .iter()
                .any(|&id| self.document_by_id(id).is_some_and(Document::is_dirty));
            Some((
                index + 1,
                self.pane_document_id(pane)?,
                id == tabs.active,
                dirty,
            ))
        })
    }

    pub(super) fn can_add_tab(&mut self) -> bool {
        if self.tab_count() >= MAX_TABS {
            self.message = format!("At most {MAX_TABS} tabs can be open");
            return false;
        }
        true
    }

    pub(super) fn new_tab(&mut self, path: Option<PathBuf>) -> Option<Effect> {
        if !self.can_add_tab() {
            self.panes.rejected_navigation = true;
            return None;
        }
        if let Some(path) = path {
            return self.request_open(path, None, OpenIntent::Tab);
        }
        let document = self.insert_scratch_buffer();
        self.open_tab_for(document);
        None
    }

    pub(super) fn unload_buffer_in_parked_tabs(&mut self, closed: DocumentId) {
        let affected: Vec<_> = self
            .panes
            .tabs
            .parked
            .iter()
            .filter(|(_, tab)| tab.recent.contains(&closed))
            .map(|(&id, tab)| {
                let mut windows = Vec::new();
                tab.tree.ids(&mut windows);
                (id, windows, tab.recent.clone())
            })
            .collect();
        for (id, windows, recent) in affected {
            let scratch = self.replace_buffer_in_windows(closed, &windows, &recent);
            self.forget_markdown_positions(closed, &windows);
            let tab = self
                .panes
                .tabs
                .parked
                .get_mut(&id)
                .expect("parked tab remains open");
            tab.recent.retain(|&id| id != closed);
            tab.recent.extend(scratch);
        }
    }

    pub(super) fn insert_scratch_buffer(&mut self) -> DocumentId {
        let id = self.panes.next_document;
        self.panes.next_document += 1;
        self.panes.documents.insert(
            id,
            ParkedDocument {
                document: Document::from_text(""),
                saving: false,
                position: Position::default(),
            },
        );
        id
    }

    pub(super) fn open_tab_for(&mut self, document: DocumentId) {
        let active = self.panes.next_pane;
        self.panes.next_pane += 1;
        let view = self.panes.documents.get(&document).map_or_else(
            || DocumentView::from(Position::from(&self.view)),
            |slot| slot.position.into(),
        );
        self.panes
            .views
            .insert(active, ParkedPane { document, view });
        let tabs = &mut self.panes.tabs;
        tabs.next += 1;
        let id = tabs.next;
        tabs.parked.insert(
            id,
            Layout {
                tree: Tree::Leaf(active),
                active,
                previous: None,
                recent: vec![document],
                bottom_terminal: None,
                quickfix: Default::default(),
                quickfix_view: Default::default(),
                explorer_left: None,
            },
        );
        self.activate_tab(id);
    }

    pub(super) fn focus_buffer_window(&mut self, document: DocumentId) -> bool {
        if self.active_document_id() == document {
            return true;
        }
        if let Some(pane) = self
            .panes
            .ids()
            .into_iter()
            .find(|&pane| self.pane_document_id(pane) == Some(document))
        {
            self.focus_existing_pane(pane);
            return true;
        }
        let destination = self.panes.tabs.parked.iter().find_map(|(&id, layout)| {
            let mut windows = Vec::new();
            layout.tree.ids(&mut windows);
            windows
                .into_iter()
                .find(|&pane| self.pane_document_id(pane) == Some(document))
                .map(|pane| (id, pane))
        });
        if let Some((id, pane)) = destination {
            self.activate_tab(id);
            self.focus_existing_pane(pane);
            return self.active_document_id() == document;
        }
        false
    }

    pub(super) fn switch_tab(&mut self, backward: bool, count: Option<usize>) {
        let tabs = &self.panes.tabs;
        let ids: Vec<_> = tabs.ordered_ids().collect();
        let at = ids.partition_point(|&id| id < tabs.active);
        let index = if backward {
            (at + ids.len() - count.unwrap_or(1) % ids.len()) % ids.len()
        } else if let Some(number) = count {
            if !(1..=ids.len()).contains(&number) {
                self.message = "No such tab".into();
                self.panes.rejected_navigation = true;
                return;
            }
            number - 1
        } else {
            (at + 1) % ids.len()
        };
        self.activate_tab(ids[index]);
    }

    fn activate_tab(&mut self, id: TabId) {
        let Some(next) = self.panes.tabs.parked.remove(&id) else {
            return;
        };
        self.remember_quickfix_editor();
        if !self.focus_view(next.active) {
            // The active window of every inactive tab has a parked view.
            self.panes.tabs.parked.insert(id, next);
            self.message = "Tab window is unavailable".into();
            return;
        }
        let panes = &mut self.panes;
        let old = Layout {
            tree: mem::replace(&mut panes.tree, next.tree),
            active: mem::replace(&mut panes.active, next.active),
            previous: mem::replace(&mut panes.previous, next.previous),
            recent: mem::replace(&mut panes.recent, next.recent),
            bottom_terminal: mem::replace(&mut panes.bottom_terminal, next.bottom_terminal),
            quickfix: mem::replace(&mut panes.quickfix, next.quickfix),
            quickfix_view: mem::replace(&mut panes.quickfix_view, next.quickfix_view),
            explorer_left: mem::replace(&mut panes.explorer_left, next.explorer_left),
        };
        let previous = mem::replace(&mut panes.tabs.active, id);
        panes.tabs.parked.insert(previous, old);
        if !self.quickfix_focused() && self.is_terminal_buffer(self.active_document_id()) {
            self.enter_terminal_input();
        }
        self.bind_current_jumps();
        self.prepare_active_viewport();
    }

    pub(super) fn clear_window_state(&mut self, window: PaneId) {
        self.forget_spell_window(window);
        self.panes.diffs.items.remove(&window);
        self.panes.jumps.remove(window);
        self.panes.half_page.remove(&window);
        self.panes.wrap_overrides.remove(&window);
        self.panes.alternate.remove(&window);
        self.panes.alternate_positions.remove(&window);
        self.panes
            .markdown_positions
            .retain(|&(pane, _), _| pane != window);
    }

    pub(super) fn request_tab_close(&mut self, force: bool) {
        if self.tab_count() == 1 {
            self.message = "Cannot close the last tab; use :q".into();
            self.panes.rejected_navigation = true;
            return;
        }
        if self.git_staging() {
            self.message = "Wait for Git staging to finish".into();
            return;
        }
        let exclusive_busy = self.panes.recent.iter().any(|&id| {
            !self.panes.tabs.open_elsewhere(id)
                && (self.is_reloading(id)
                    || if id == self.active_document_id() {
                        self.saving
                    } else {
                        self.panes
                            .documents
                            .get(&id)
                            .is_some_and(|slot| slot.saving)
                    })
        });
        if exclusive_busy {
            self.message = "Cannot close tab while a save or reload is in progress".into();
            self.panes.rejected_navigation = true;
            return;
        }
        self.cancel_open();
        if force {
            self.finish_tab_close();
        } else {
            self.continue_tab_close(BTreeMap::new());
        }
    }

    fn continue_tab_close(&mut self, discard: BTreeMap<DocumentId, u64>) {
        // Start at the focused buffer, then others in most recently used order.
        let target = self.panes.recent.iter().rev().copied().find(|&id| {
            !self.panes.tabs.open_elsewhere(id)
                && self
                    .document_by_id(id)
                    .is_some_and(|doc| doc.is_dirty() && discard.get(&id) != Some(&doc.revision()))
        });
        if let Some(target) = target {
            self.panes.tabs.closing = Some(CloseTab {
                target,
                saving_revision: None,
                discard,
            });
        } else {
            self.finish_tab_close();
        }
    }

    pub(crate) fn tab_close_prompt(&self) -> Option<(DocumentId, String, bool)> {
        let close = self.panes.tabs.closing.as_ref()?;
        let doc = self.document_by_id(close.target)?;
        if let Some(label) = self.item_label(close.target) {
            return Some((close.target, label, close.saving_revision.is_some()));
        }
        let label = doc
            .path()
            .and_then(|path| path.file_name())
            .filter(|name| {
                !self.open_buffers().any(|(id, other)| {
                    id != close.target
                        && other.path().and_then(|path| path.file_name()) == Some(*name)
                })
            })
            .map_or_else(
                || buffer_label(close.target, doc),
                |name| name.to_string_lossy().into_owned(),
            );
        Some((close.target, label, close.saving_revision.is_some()))
    }

    pub(super) fn tab_close_input(&mut self, input: Input) -> Option<Effect> {
        if matches!(input, Input::Escape | Input::Control('c')) {
            self.panes.tabs.closing = None;
            return None;
        }
        if !self.close_choices_visible() {
            return None;
        }
        let mut close = self.panes.tabs.closing.take()?;
        if close.saving_revision.is_some() {
            self.panes.tabs.closing = Some(close);
            return None;
        }
        match input {
            Input::Char('d') => {
                if let Some(doc) = self.document_by_id(close.target) {
                    close.discard.insert(close.target, doc.revision());
                }
                self.continue_tab_close(close.discard);
            }
            Input::Char('s') => {
                let id = close.target;
                let (doc, saving, cursor) = if id == self.active_document_id() {
                    (&mut self.document, &mut self.saving, self.view.cursor)
                } else {
                    let slot = self.panes.documents.get_mut(&id)?;
                    (&mut slot.document, &mut slot.saving, slot.position.cursor)
                };
                match doc.prepare_save(cursor) {
                    Ok(request) => {
                        *saving = true;
                        close.saving_revision = Some(doc.revision());
                        self.panes.tabs.closing = Some(close);
                        return Some(Effect::SaveTabBuffer {
                            document: id,
                            request,
                        });
                    }
                    Err(error) => {
                        self.message = format!("Cannot save: {error}");
                        self.panes.tabs.closing = Some(close);
                    }
                }
            }
            _ => self.panes.tabs.closing = Some(close),
        }
        None
    }

    pub fn may_choose_close(&self) -> bool {
        self.close_choices_visible()
            && self
                .panes
                .tabs
                .closing
                .as_ref()
                .is_none_or(|close| close.saving_revision.is_none())
    }

    pub fn save_may_close_buffer(&self, id: DocumentId) -> bool {
        self.panes.close_after_save.contains_key(&id)
            || self
                .panes
                .tabs
                .closing
                .as_ref()
                .is_some_and(|close| close.target == id && close.saving_revision.is_some())
    }

    pub(super) fn take_tab_close_save(&mut self, id: DocumentId) -> Option<CloseTab> {
        self.panes
            .tabs
            .closing
            .as_ref()
            .filter(|p| p.target == id && p.saving_revision.is_some())?;
        self.panes.tabs.closing.take()
    }

    pub(super) fn after_tab_close_save(&mut self, id: DocumentId, close: CloseTab) {
        if self
            .document_by_id(id)
            .is_some_and(|doc| !doc.is_dirty() && Some(doc.revision()) == close.saving_revision)
        {
            self.continue_tab_close(close.discard);
        } else {
            self.message = "Written; tab kept open (newer edits remain)".into();
        }
    }

    fn finish_tab_close(&mut self) {
        let tabs = &self.panes.tabs;
        let old = tabs.active;
        let next = tabs
            .parked
            .range(old..)
            .next()
            .or_else(|| tabs.parked.last_key_value());
        let Some((&next, _)) = next else {
            return;
        };
        self.activate_tab(next);
        let Some(closed) = self.panes.tabs.parked.remove(&old) else {
            return;
        };
        let mut windows = Vec::new();
        closed.tree.ids(&mut windows);
        for window in windows {
            self.panes.views.remove(&window);
            self.clear_window_state(window);
        }
        for id in closed.recent {
            if !self.panes.recent.contains(&id) && !self.panes.tabs.open_elsewhere(id) {
                self.drop_parked_buffer(id);
            }
        }
    }
}
