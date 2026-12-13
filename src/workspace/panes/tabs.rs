//! Switch whole window layouts without moving or duplicating their buffers.
use super::{
    BottomTerminal, Document, DocumentId, DocumentView, Effect, OpenIntent, PaneId, ParkedDocument,
    Position, Tree, Window, WindowMemory, Workspace, buffers::SaveTarget,
    open_item::WriteDestination,
};
use crate::editing::Input;
use std::{collections::BTreeMap, mem, path::PathBuf};

mod restoration;
pub use restoration::ProjectWorkspace;

const MAX_TABS: usize = 64;
pub(super) type TabId = usize;

pub(in crate::workspace) struct Layout {
    pub(super) tree: Tree,
    pub(super) active: PaneId,
    pub(super) previous: Option<PaneId>,
    pub(in crate::workspace) recent: Vec<DocumentId>,
    pub(super) bottom_terminal: Option<BottomTerminal>,
    pub(in crate::workspace) quickfix: super::super::picker::Quickfix,
    pub(super) quickfix_view: super::quickfix::QuickfixView,
    pub(super) explorer_left: Option<PaneId>,
    pub(super) windows: BTreeMap<PaneId, Window>,
}

impl Layout {
    fn new(
        tree: Tree,
        active: PaneId,
        recent: Vec<DocumentId>,
        windows: BTreeMap<PaneId, Window>,
    ) -> Self {
        Self {
            tree,
            active,
            previous: None,
            recent,
            bottom_terminal: None,
            quickfix: Default::default(),
            quickfix_view: Default::default(),
            explorer_left: None,
            windows,
        }
    }

    fn single(id: PaneId, document: DocumentId, window: Window) -> Self {
        Self::new(
            Tree::Leaf(id),
            id,
            vec![document],
            BTreeMap::from([(id, window)]),
        )
    }

    pub(super) fn active_memory_mut(&mut self) -> &mut WindowMemory {
        &mut self
            .windows
            .get_mut(&self.active)
            .expect("focused window belongs to layout")
            .memory
    }

    pub(super) fn forget_window(&mut self, id: PaneId) {
        if self.previous == Some(id) {
            self.previous = None;
        }
        if self.explorer_left == Some(id) {
            self.explorer_left = None;
        }
        self.quickfix_view.forget_editor(id);
        if let Some(terminal) = &mut self.bottom_terminal
            && let Some(split) = &mut terminal.split
        {
            if split.window == id {
                terminal.split = None;
            } else if split.return_to == Some(id) {
                split.return_to = None;
            }
        }
    }

    pub(super) fn forget_buffer(&mut self, closed: DocumentId) {
        self.recent.retain(|&id| id != closed);
        for window in self.windows.values_mut() {
            window.memory.forget_buffer(closed);
        }
        if self
            .bottom_terminal
            .is_some_and(|terminal| terminal.buffer == closed)
        {
            self.bottom_terminal = None;
        }
    }

    pub(super) fn ids(&self) -> Vec<PaneId> {
        let mut ids = Vec::new();
        self.tree.ids(&mut ids);
        ids
    }
}

pub(in crate::workspace) struct Tabs {
    // Only the focused window of this layout lends its view to Workspace.
    // Every other window keeps its view in its own layout.
    pub(in crate::workspace) layout: Layout,
    active: TabId,
    next: TabId,
    parked: BTreeMap<TabId, Layout>,
    pub(super) closing: Option<CloseTab>,
}

impl Tabs {
    pub(super) fn new() -> Self {
        Self {
            layout: Layout::single(0, 0, Window::default()),
            active: 0,
            next: 0,
            parked: BTreeMap::new(),
            closing: None,
        }
    }

    pub(super) fn layout(&self, id: TabId) -> Option<&Layout> {
        if id == self.active {
            Some(&self.layout)
        } else {
            self.parked.get(&id)
        }
    }

    pub(super) fn layout_mut(&mut self, id: TabId) -> Option<&mut Layout> {
        if id == self.active {
            Some(&mut self.layout)
        } else {
            self.parked.get_mut(&id)
        }
    }

    pub(super) fn window(&self, id: PaneId) -> Option<&Window> {
        self.layout.windows.get(&id).or_else(|| {
            self.parked
                .values()
                .find_map(|layout| layout.windows.get(&id))
        })
    }

    pub(super) fn window_mut(&mut self, id: PaneId) -> Option<&mut Window> {
        self.layout.windows.get_mut(&id).or_else(|| {
            self.parked
                .values_mut()
                .find_map(|layout| layout.windows.get_mut(&id))
        })
    }

    pub(super) fn windows_mut(&mut self) -> impl Iterator<Item = (PaneId, &mut Window)> {
        std::iter::once(&mut self.layout)
            .chain(self.parked.values_mut())
            .flat_map(|layout| layout.windows.iter_mut().map(|(&id, window)| (id, window)))
    }

    // Pane IDs increase globally. Preserve the earliest-window preference of
    // callers selecting a position for a buffer shown in more than one layout.
    pub(super) fn parked_view_for(&self, document: DocumentId) -> Option<&DocumentView> {
        std::iter::once(&self.layout)
            .chain(self.parked.values())
            .flat_map(|layout| layout.windows.iter())
            .filter_map(|(&id, window)| {
                let pane = window.parked.as_ref()?;
                (pane.document == document).then_some((id, &pane.view))
            })
            .min_by_key(|&(id, _)| id)
            .map(|(_, view)| view)
    }

    pub(super) fn view(&self, pane: PaneId) -> Option<&super::ParkedPane> {
        self.window(pane)?.parked.as_ref()
    }

    pub(super) fn views_mut(&mut self) -> impl Iterator<Item = &mut super::ParkedPane> {
        self.windows_mut()
            .filter_map(|(_, window)| window.parked.as_mut())
    }

    pub(in crate::workspace) fn map_window_positions(
        &mut self,
        id: DocumentId,
        start: usize,
        removed: usize,
        inserted: usize,
        following: Option<usize>,
    ) {
        for (_, window) in self.windows_mut() {
            if let Some(position) = window.memory.markdown.get_mut(&id) {
                position.translate(start, removed, inserted);
            }
            if let Some(alternate) = window
                .memory
                .alternate
                .as_mut()
                .filter(|alternate| alternate.document == id)
            {
                alternate.position.cursor =
                    super::translate(alternate.position.cursor, start, removed, inserted);
            }
            if let Some(pane) = window.parked.as_mut().filter(|pane| pane.document == id) {
                pane.view.map_positions(start, removed, inserted, following);
            }
        }
    }

    pub(in crate::workspace) fn normalize_window_positions(
        &mut self,
        id: DocumentId,
        document: &Document,
        clear_selection: bool,
    ) {
        for pane in self.views_mut().filter(|pane| pane.document == id) {
            pane.view.normalize_positions(document, clear_selection);
        }
    }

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

#[derive(Default)]
pub(in crate::workspace) struct CloseTab {
    target: DocumentId,
    session: bool,
    save_all: bool,
    pub(super) saving_revision: Option<u64>,
    // Do not discard anything until every exclusive dirty buffer is authorized.
    discard: BTreeMap<DocumentId, u64>,
}

pub(crate) struct CloseRow {
    pub(crate) id: DocumentId,
    pub(crate) tabs: String,
    pub(crate) name: String,
    pub(crate) scratch: bool,
}

impl Workspace {
    pub fn tab_count(&self) -> usize {
        self.panes.tabs.parked.len() + 1
    }

    pub(crate) fn tab_labels(&self) -> impl Iterator<Item = (usize, DocumentId, bool, bool)> + '_ {
        let tabs = &self.panes.tabs;
        tabs.ordered_ids().enumerate().filter_map(|(index, id)| {
            let layout = tabs.layout(id)?;
            let dirty = layout
                .recent
                .iter()
                .any(|&id| self.document_by_id(id).is_some_and(Document::is_dirty));
            Some((
                index + 1,
                self.pane_document_id(layout.active)?,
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

    pub(super) fn unload_buffer_in_parked_tabs(
        &mut self,
        closed: DocumentId,
        replacement: Option<(PaneId, DocumentId)>,
    ) {
        let affected: Vec<_> = self
            .panes
            .tabs
            .parked
            .iter()
            .filter_map(|(&id, tab)| tab.recent.contains(&closed).then_some(id))
            .collect();
        for id in affected {
            self.unload_buffer_in_tab(id, closed, replacement);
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
        let tabs = &mut self.panes.tabs;
        tabs.next += 1;
        let id = tabs.next;
        tabs.parked.insert(
            id,
            Layout::single(active, document, Window::parked(document, view)),
        );
        self.activate_tab(id);
    }

    pub(super) fn buffer_memberships(&self) -> BTreeMap<DocumentId, Vec<(usize, bool)>> {
        let tabs = &self.panes.tabs;
        let mut membership = BTreeMap::<_, Vec<_>>::new();
        for (index, id) in tabs.ordered_ids().enumerate() {
            let layout = tabs.layout(id).expect("listed tab has a layout");
            let mut visible: Vec<_> = layout
                .windows
                .values()
                .filter_map(|window| Some(window.parked.as_ref()?.document))
                .collect();
            if id == tabs.active {
                visible.push(self.active_document_id());
            }
            for &buffer in &layout.recent {
                membership
                    .entry(buffer)
                    .or_default()
                    .push((index + 1, visible.contains(&buffer)));
            }
        }
        membership
    }

    pub(in crate::workspace) fn focus_buffer_window(&mut self, document: DocumentId) -> bool {
        self.focus_open_item_window(document).is_ok()
    }

    pub(super) fn find_open_item_window(
        &self,
        document: DocumentId,
        placement: super::Placement,
    ) -> Option<(TabId, PaneId)> {
        let tabs = &self.panes.tabs;
        let shows_document = |tab, pane| self.window_shows_item(tab, pane, document, placement);
        if let Some(pane) = std::iter::once(self.active_pane())
            .chain(self.panes.ids())
            .find(|&pane| shows_document(tabs.active, pane))
        {
            return Some((tabs.active, pane));
        }
        tabs.parked.iter().find_map(|(&tab, layout)| {
            layout
                .ids()
                .into_iter()
                .find(|&pane| shows_document(tab, pane))
                .map(|pane| (tab, pane))
        })
    }

    pub(in crate::workspace) fn focus_open_item_window(
        &mut self,
        document: DocumentId,
    ) -> Result<(), &'static str> {
        let placement = self
            .item_placement(document)
            .ok_or("This buffer is no longer open")?;
        let (tab, pane) = self
            .find_open_item_window(document, placement)
            .ok_or_else(|| placement.missing_window())?;
        if tab == self.panes.tabs.active {
            if placement != super::Placement::Reusable && self.quickfix_focused() {
                self.leave_quickfix_window();
            }
            if pane != self.active_pane() {
                self.focus_existing_pane(pane);
            }
            return Ok(());
        }
        self.activate_tab(tab);
        if self.quickfix_focused() {
            self.leave_quickfix_window();
            if self.active_pane() == pane && self.is_terminal_buffer(document) {
                self.enter_terminal_input();
            }
        }
        self.focus_existing_pane(pane);
        if self.active_document_id() == document {
            Ok(())
        } else {
            Err(placement.missing_window())
        }
    }

    pub(super) fn focus_pane_in_parked_tab(&mut self, pane: PaneId) -> bool {
        let destination = self
            .panes
            .tabs
            .parked
            .iter()
            .find_map(|(&id, layout)| layout.windows.contains_key(&pane).then_some(id));
        let Some(id) = destination else {
            return false;
        };
        self.activate_tab(id);
        if self.panes.tabs.active != id {
            return false;
        }
        if self.active_pane() != pane {
            self.focus_existing_pane(pane);
        }
        self.active_pane() == pane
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

    pub(super) fn active_tab_id(&self) -> TabId {
        self.panes.tabs.active
    }

    pub(super) fn focus_tab(&mut self, id: TabId) -> bool {
        self.activate_tab(id);
        self.active_tab_id() == id
    }

    fn activate_tab(&mut self, id: TabId) {
        let Some(mut next) = self.panes.tabs.parked.remove(&id) else {
            return;
        };
        self.remember_quickfix_editor();
        let window = next
            .windows
            .get_mut(&next.active)
            .and_then(|window| window.parked.take())
            .expect("parked tab keeps a view for its focused window");
        self.load_window(window);
        let tabs = &mut self.panes.tabs;
        let previous = mem::replace(&mut tabs.active, id);
        let old = mem::replace(&mut tabs.layout, next);
        tabs.parked.insert(previous, old);
        if !self.quickfix_focused() && self.is_terminal_buffer(self.active_document_id()) {
            self.enter_terminal_input();
        }
        self.bind_current_jumps();
        self.prepare_active_viewport();
    }

    pub(super) fn retire_window(&mut self, window: PaneId) {
        self.panes.diffs.items.remove(&window);
        self.panes.jumps.remove(window);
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
        let exclusive_busy = self.panes.tabs.layout.recent.iter().any(|&id| {
            !self.panes.tabs.open_elsewhere(id)
                && self.buffer_by_id(id).is_some_and(|buffer| buffer.is_busy())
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
            self.continue_tab_close(CloseTab::default());
        }
    }

    pub(super) fn review_session_close(&mut self) {
        self.cancel_open();
        self.continue_tab_close(CloseTab {
            session: true,
            ..Default::default()
        });
    }

    fn unresolved(&self, close: &CloseTab) -> Vec<DocumentId> {
        let mut ids = self
            .panes
            .tabs
            .layout
            .recent
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>();
        if close.session {
            ids.extend(
                self.open_documents()
                    .map(|(id, _)| id)
                    .filter(|id| !self.panes.tabs.layout.recent.contains(id)),
            );
        }
        ids.retain(|&id| {
            (close.session || !self.panes.tabs.open_elsewhere(id))
                && self.document_by_id(id).is_some_and(|doc| {
                    doc.is_dirty() && close.discard.get(&id) != Some(&doc.revision())
                })
        });
        ids
    }

    fn continue_tab_close(&mut self, mut close: CloseTab) {
        if let Some(&target) = self.unresolved(&close).first() {
            close.target = target;
            close.saving_revision = None;
            self.panes.tabs.closing = Some(close);
            self.renew_confirmation();
        } else if close.session {
            if !self.begin_pi_quit() {
                self.should_quit = true;
            }
        } else {
            self.finish_tab_close();
        }
    }

    pub(crate) fn reviewing_quit(&self) -> bool {
        self.panes.tabs.closing.as_ref().is_some_and(|c| c.session)
    }

    pub(crate) fn close_rows(&self) -> Vec<CloseRow> {
        let Some(close) = &self.panes.tabs.closing else {
            return Vec::new();
        };
        let memberships = self.buffer_memberships();
        self.unresolved(close)
            .into_iter()
            .filter_map(|id| {
                let item = self.open_item(id)?;
                let doc = item.document;
                let tabs = memberships
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .map(|(tab, _)| tab.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let scratch = matches!(item.write_destination(), Some(WriteDestination::Scratch));
                let name = if let Some(label) = item.special_label() {
                    label
                } else if let Some(path) = doc.path() {
                    self.launch_directory
                        .as_deref()
                        .and_then(|dir| path.strip_prefix(dir).ok())
                        .unwrap_or(path)
                        .display()
                        .to_string()
                } else if scratch {
                    let snippet: String = doc
                        .snapshot()
                        .byte_slice(..doc.line_end(0))
                        .chunks()
                        .flat_map(str::chars)
                        .take(40)
                        .collect();
                    format!("Scratch #{id}: {snippet}")
                } else {
                    item.label()
                };
                Some(CloseRow {
                    id,
                    tabs,
                    name,
                    scratch,
                })
            })
            .collect()
    }

    pub(crate) fn tab_close_prompt(&self) -> Option<(DocumentId, bool)> {
        let close = self.panes.tabs.closing.as_ref()?;
        Some((close.target, close.saving_revision.is_some()))
    }

    pub(super) fn visit_close_target(&mut self, id: DocumentId) {
        if self.quickfix_focused() {
            self.leave_quickfix_window();
        }
        if self.focus_buffer_window(id) {
            return;
        }
        if !self.panes.tabs.layout.recent.contains(&id)
            && let Some((&tab, _)) = self
                .panes
                .tabs
                .parked
                .iter()
                .find(|(_, layout)| layout.recent.contains(&id))
        {
            self.activate_tab(tab);
        }
        self.switch_window_buffer(id);
    }

    /// The frontend starts one write at a time; a failed write or Esc stops the chain.
    pub fn next_close_save(&mut self) -> Option<(DocumentId, crate::document::SaveRequest)> {
        let close = self.panes.tabs.closing.as_ref()?;
        if !close.save_all || close.saving_revision.is_some() {
            return None;
        }
        // Save all was already authorized. The previous frame hid choices
        // while saving; it must not gate the next write or require another key.
        let close = self.panes.tabs.closing.take()?;
        self.save_close_target(close)
    }

    fn save_close_target(
        &mut self,
        mut close: CloseTab,
    ) -> Option<(DocumentId, crate::document::SaveRequest)> {
        let id = close.target;
        let retry = if close.session { ":qa" } else { ":tabclose" };
        let Some(destination) = self.open_item(id).and_then(|item| item.write_destination()) else {
            self.review_unsupported_close_save(id, retry);
            return None;
        };
        let buffer = self.buffer_by_id(id)?;
        if buffer.is_busy() {
            // Drop the review: the pending operation may resolve its dirty target.
            self.message =
                format!("Cannot save: a save or reload is in progress. Wait, then retry {retry}");
            return None;
        }
        if matches!(destination, WriteDestination::Scratch) {
            self.visit_close_target(id);
            if self.active_document_id() == id {
                self.ask_destination(super::SaveIntent::Close(close));
            }
            return None;
        }
        match self.start_buffer_save(id, SaveTarget::BackingFile) {
            Ok(save) => {
                close.saving_revision = Some(save.revision);
                self.panes.tabs.closing = Some(close);
                Some((id, save.request))
            }
            Err(error) => {
                self.visit_close_target(id);
                self.message = format!("Cannot save: {error}");
                None
            }
        }
    }

    pub(super) fn tab_close_input(&mut self, input: Input) -> Option<Effect> {
        if matches!(input, Input::Escape | Input::Control('c')) {
            self.panes.tabs.closing = None;
            return None;
        }
        if !self.confirmation_choices_visible() {
            return None;
        }
        let mut close = self.panes.tabs.closing.take()?;
        if close.saving_revision.is_some() {
            self.panes.tabs.closing = Some(close);
            return None;
        }
        match input {
            Input::Enter => self.visit_close_target(close.target),
            Input::Down | Input::Up | Input::Char('j' | 'k') => {
                let ids = self.unresolved(&close);
                let current = ids.iter().position(|&id| id == close.target)?;
                let step = if matches!(input, Input::Down | Input::Char('j')) {
                    1
                } else {
                    ids.len() - 1
                };
                let target = ids[(current + step) % ids.len()];
                if target != close.target {
                    close.target = target;
                    self.renew_confirmation();
                }
                self.panes.tabs.closing = Some(close);
            }
            Input::Char('d') => {
                if let Some(doc) = self.document_by_id(close.target) {
                    close.discard.insert(close.target, doc.revision());
                }
                self.continue_tab_close(close);
            }
            Input::Char('s' | 'a') => {
                close.save_all |= input == Input::Char('a');
                let (document, request) = self.save_close_target(close)?;
                return Some(Effect::SaveTabBuffer { document, request });
            }
            _ => self.panes.tabs.closing = Some(close),
        }
        None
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
            self.continue_tab_close(close);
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
        if self.owns_pi_tab(old) {
            self.close_pi_tab_view();
        }
        for (window, _) in closed.windows {
            self.retire_window(window);
        }
        for id in closed.recent {
            // Closing the layout hides Pi without unloading the session's
            // buffers. Explicit buffer closure still parks them as before.
            if !matches!(self.item_placement(id), Some(super::Placement::Pi(_)))
                && !self.panes.tabs.layout.recent.contains(&id)
                && !self.panes.tabs.open_elsewhere(id)
            {
                self.drop_parked_buffer(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{document::Transaction, editing::Command};
    use std::fs;

    #[test]
    fn close_review_cannot_save_a_hidden_buffer_while_it_reloads() {
        for action in ['s', 'a'] {
            let dir = tempfile::tempdir().unwrap();
            let reloading = dir.path().join("reloading.txt");
            let other = dir.path().join("other.txt");
            fs::write(&reloading, "original\n").unwrap();
            fs::write(&other, "original\n").unwrap();
            let mut workspace = Workspace::open(&reloading).unwrap();
            let reload_id = workspace.active_document_id();
            workspace
                .document
                .apply(Transaction::replace(0..8, "edited"), 0, 0)
                .unwrap();
            let Some(Effect::Reload(check)) = workspace.execute(Command::Reload {
                discard_edits: true,
            }) else {
                panic!("expected a reload");
            };
            let Some(Effect::Open(open)) = workspace.new_tab(Some(other.clone())) else {
                panic!("expected a file open");
            };
            workspace.finish_open(open.read(None));
            let other_id = workspace.active_document_id();
            assert_ne!(other_id, reload_id);
            workspace
                .document
                .apply(Transaction::replace(0..8, "saved"), 0, 0)
                .unwrap();

            workspace.execute(Command::QuitAll { force: false });
            assert_eq!(workspace.tab_close_prompt(), Some((other_id, false)));
            workspace.handle(Input::Char('j'));
            assert_eq!(workspace.tab_close_prompt(), Some((reload_id, false)));
            assert!(workspace.handle(Input::Char(action)).is_none());
            assert!(workspace.message.contains("save or reload"));
            assert_eq!(workspace.active_document_id(), other_id);
            assert!(workspace.tab_close_prompt().is_none());
            assert!(workspace.next_close_save().is_none());
            assert!(!workspace.any_saving_buffers());
            assert!(!workspace.should_quit);
            assert!(workspace.document_by_id(reload_id).unwrap().is_dirty());
            assert!(workspace.document.is_dirty());
            assert_eq!(fs::read_to_string(&reloading).unwrap(), "original\n");
            assert_eq!(fs::read_to_string(&other).unwrap(), "original\n");

            workspace.execute(Command::QuitAll { force: false });
            let Some(Effect::SaveTabBuffer { document, request }) =
                workspace.handle(Input::Char('a'))
            else {
                panic!("the other buffer is available to save");
            };
            assert_eq!(document, other_id);
            workspace.finish_pane_save(document, workspace.active_pane(), request.write(), false);
            assert_eq!(fs::read_to_string(other).unwrap(), "saved\n");
            assert!(workspace.next_close_save().is_none());
            assert!(workspace.message.contains("save or reload"));
            assert!(workspace.message.contains("retry :qa"));
            assert!(workspace.tab_close_prompt().is_none());
            assert!(!workspace.any_saving_buffers());
            assert!(!workspace.should_quit);

            workspace.finish_reload(check.read());
            assert!(workspace.tab_close_prompt().is_none());
            assert!(!workspace.should_quit);
            assert!(!workspace.document_by_id(reload_id).unwrap().is_dirty());
            assert_eq!(fs::read_to_string(reloading).unwrap(), "original\n");
        }
    }
}
