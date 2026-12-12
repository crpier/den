//! A single session-local trail. Keep identities, not a result snapshot or an
//! editor with pending commands. Rebuild the source before applying the trail.
use super::{
    AtomicBool, Candidate, DocumentId, Effect, MAX_PATTERN_BYTES, Ordering, PathBuf, Picker,
    ProjectScope, PromptEditor, SearchMode, Source, Target, Work, Workspace,
};
use std::collections::{HashMap, HashSet};

#[derive(Eq, Hash, PartialEq)]
enum Identity {
    Path(PathBuf),
    Buffer(DocumentId),
    Location(PathBuf, (usize, usize), String),
    Diagnostic(DocumentId, usize, String),
    Branch(PathBuf, String),
    Heading(String),
    Key(&'static str, &'static str, &'static str),
}

impl Target {
    fn identity(&self, label: &str) -> Option<Identity> {
        Some(match self {
            Self::Path { root, relative } => Identity::Path(root.join(relative)),
            Self::SavedPath(path) | Self::Project(path) | Self::ChangedPath { path, .. } => {
                Identity::Path(path.clone())
            }
            Self::MarkdownHeading { .. } => Identity::Heading(label.into()),
            Self::Keybinding(binding, _) => {
                Identity::Key(binding.context.label(), binding.mode, binding.mapping)
            }
            Self::Document { id, .. } => Identity::Buffer(*id),
            Self::Diagnostic {
                document,
                issue,
                detail,
                ..
            } => Identity::Diagnostic(*document, issue.range.start, detail.clone()),
            Self::Grep(hit) => Identity::Location(hit.path(), hit.position(), hit.text().into()),
            Self::Pinned(hit) => Identity::Location(hit.path.clone(), hit.at, hit.text.clone()),
            Self::Branch { root, name, .. } => Identity::Branch(root.to_path_buf(), name.clone()),
            _ => return None,
        })
    }
}

impl Work {
    pub(super) fn scope(&self) -> Option<&ProjectScope> {
        match self {
            Self::Discover(scope)
            | Self::Filesystem(scope)
            | Self::ChangedFiles(scope)
            | Self::Branches(scope)
            | Self::Grep { scope, .. } => Some(scope),
            _ => None,
        }
    }
}

pub(in crate::workspace) struct LastPicker {
    source: Source,
    scope: Option<ProjectScope>,
    bookmark_root: Option<PathBuf>,
    outline: Option<crate::workspace::lookups::Origin>,
    all_keymaps: bool,
    query: String,
    mode: SearchMode,
    fixed_search: Option<(String, bool)>,
    live_whole_word: bool,
    grep_options: super::grep::Options,
    anchors: Anchors,
}

pub(super) struct Anchors {
    selected: Option<Identity>,
    first: Option<Identity>,
    marks: Vec<Identity>,
}

pub(super) struct Restored {
    selected: Option<usize>,
    first: Option<usize>,
    marks: Vec<usize>,
    missing: bool,
}

impl LastPicker {
    pub(super) fn scope(&self) -> Option<ProjectScope> {
        self.scope.clone()
    }

    pub(super) fn capture(picker: &Picker) -> Option<Self> {
        if !matches!(
            picker.source,
            Source::Git
                | Source::Projects
                | Source::MarkdownHeadings
                | Source::Keybindings
                | Source::Filesystem
                | Source::ChangedFiles
                | Source::Branches
                | Source::Recent
                | Source::Documents
                | Source::Diagnostics
                | Source::Bookmarks
                | Source::Quickfix
                | Source::Grep
                | Source::LiveGrep
                | Source::Todos
        ) {
            return None;
        }
        // Contextual help over an existing investigation is not a new trail.
        if picker
            .keymap_scope
            .as_ref()
            .is_some_and(|scope| scope.previous.is_some())
        {
            return None;
        }
        let identity = |&index: &usize| {
            let row = picker.candidates.as_ref()?.get(index)?;
            row.target.identity(&row.label)
        };
        let (rows, selected, first) = match &picker.review {
            Some(filtered) => (&filtered.matches, filtered.selected, filtered.first_visible),
            None => (&picker.matches, picker.selected, picker.first_visible),
        };
        Some(Self {
            source: picker.source,
            scope: picker.scope.clone(),
            bookmark_root: picker.bookmark_root.clone(),
            outline: picker
                .candidates
                .as_ref()
                .and_then(|rows| match rows.first()?.target {
                    Target::MarkdownHeading { origin, .. } => Some(origin),
                    _ => None,
                }),
            all_keymaps: picker.shows_all_keymaps(),
            query: picker.query().into(),
            mode: picker.mode,
            fixed_search: picker.fixed_search.clone(),
            live_whole_word: picker.live_whole_word,
            grep_options: picker.grep_options,
            anchors: Anchors {
                selected: rows.get(selected).and_then(identity),
                first: rows.get(first).and_then(identity),
                marks: picker.marked.order.iter().filter_map(identity).collect(),
            },
        })
    }
}

impl Anchors {
    // Large discovery results are reconciled on the picker worker. Allocate
    // slots only for the bounded set of saved keys, never for the whole tree.
    pub(super) fn resolve(self, rows: &[Candidate], canceled: &AtomicBool) -> Restored {
        let mut wanted: HashMap<_, _> = self
            .marks
            .iter()
            .chain(&self.selected)
            .chain(&self.first)
            .map(|key| (key, None))
            .collect();
        for (index, row) in rows.iter().enumerate() {
            if wanted.is_empty() || canceled.load(Ordering::Relaxed) {
                break;
            }
            if let Some(key) = row.target.identity(&row.label)
                && let Some(slot) = wanted.get_mut(&key)
            {
                // Duplicate locations are ambiguous; never restore to a guess.
                if slot.is_some() {
                    wanted.remove(&key);
                } else {
                    *slot = Some(index);
                }
            }
        }
        let lookup = |key: &Identity| wanted.get(key).copied().flatten();
        let marks: Vec<_> = self.marks.iter().filter_map(lookup).collect();
        let selected = self.selected.as_ref().and_then(lookup);
        Restored {
            selected,
            first: self.first.as_ref().and_then(lookup),
            missing: marks.len() != self.marks.len()
                || self.selected.is_some() && selected.is_none(),
            marks,
        }
    }
}

impl Picker {
    pub(super) fn finish_ranking(&mut self) {
        if let Some(restored) = self.restore.take() {
            let row = |index| self.matches.iter().position(|&i| i == index);
            let selected = restored.selected.and_then(row);
            self.selected = selected.unwrap_or_default();
            self.first_visible = restored
                .first
                .and_then(row)
                .unwrap_or_default()
                .min(self.selected);
            self.marked.order = restored.marks;
            self.marked.members = self.marked.order.iter().copied().collect();
            if restored.missing || restored.selected.is_some() && selected.is_none() {
                self.acceptance = None;
                self.error = Some("Results changed · check selection and marks".into());
            }
        }
        self.marked.order = self.marked.ranked(&self.matches);
        if self.is_empty() && self.marked.is_empty() {
            self.acceptance = None;
        }
    }

    pub(super) fn mark_counts(&self, workspace: &Workspace) -> (usize, usize) {
        let mut files = HashSet::new();
        let mut buffers = HashSet::new();
        let mut locations = 0;
        let Some(rows) = self.candidates.as_ref() else {
            return (0, 0);
        };
        for &index in &self.marked.order {
            let target = &rows[index].target;
            match target {
                Target::Document { id, .. } | Target::Diagnostic { document: id, .. } => {
                    buffers.insert(*id);
                    if workspace
                        .document_by_id(*id)
                        .and_then(|doc| doc.path())
                        .is_none()
                    {
                        continue;
                    }
                }
                Target::Lookup(hit) => {
                    files.insert(hit.path.clone());
                }
                Target::Grep(hit) => {
                    files.insert(hit.path());
                }
                Target::Pinned(hit) => {
                    files.insert(hit.path.clone());
                }
                Target::Path { root, relative } => {
                    files.insert(root.join(relative));
                }
                Target::SavedPath(path) | Target::ChangedPath { path, .. } => {
                    files.insert(path.clone());
                }
                _ => continue,
            }
            locations += 1;
        }
        (files.len() + buffers.len(), locations)
    }
}

impl Workspace {
    pub(in crate::workspace) fn resume_picker(&mut self) -> Option<Effect> {
        let Some(last) = self.last_picker.take() else {
            self.message = "No picker to resume".into();
            return None;
        };
        self.cancel_open();
        self.cancel_clipboard_paste();
        let scope = last
            .scope()
            .unwrap_or_else(|| self.project_facts().picker_scope());
        let effect = match last.source {
            Source::Git => self.start_picker_with_scope(Some(("", scope))),
            Source::Projects => self.start_projects(),
            Source::MarkdownHeadings => {
                if !last.outline?.same_view(self.lookup_origin()) {
                    self.last_picker = Some(last);
                    self.message =
                        "Return to the original Markdown window to resume the outline".into();
                    return None;
                }
                self.pick_markdown_headings();
                None
            }
            Source::Keybindings => {
                self.start_buffer_keymaps();
                if last.all_keymaps {
                    self.picker.as_mut()?.toggle_keymap_scope();
                }
                None
            }
            Source::Filesystem => {
                self.start_picker_work(Source::Filesystem, Work::Filesystem(scope))
            }
            Source::ChangedFiles => {
                self.start_picker_work(Source::ChangedFiles, Work::ChangedFiles(scope))
            }
            Source::Branches => self.start_picker_work(Source::Branches, Work::Branches(scope)),
            Source::Recent => self.start_recent_files(),
            Source::Documents => self.start_picker(None),
            Source::Diagnostics => self.start_diagnostics_picker(),
            Source::Quickfix => self.start_quickfix_picker(),
            Source::Bookmarks => {
                let root = last.bookmark_root?;
                let mut picker =
                    Picker::with_candidates(Source::Bookmarks, self.bookmark_candidates(&root));
                picker.bookmark_root = Some(root);
                self.picker = Some(picker);
                None
            }
            Source::Todos => self.start_todo_search(last.grep_options, scope),
            Source::Grep => {
                let (query, word) = last.fixed_search?;
                self.start_grep_search(query, word, last.grep_options, scope)
            }
            Source::LiveGrep => {
                self.start_live_grep(last.live_whole_word);
                let picker = self.picker.as_mut()?;
                picker.grep_options = last.grep_options;
                picker.scope = Some(scope);
                None
            }
            _ => return None,
        };
        let picker = self.picker.as_mut()?;
        picker.mode = last.mode;
        *picker.query_editor_mut() = PromptEditor::new(&last.query, MAX_PATTERN_BYTES);
        if let Some(rows) = &picker.candidates {
            picker.restore = Some(last.anchors.resolve(rows, &AtomicBool::new(false)));
            return picker.refresh();
        }
        let effect = if picker.is_live_grep() {
            self.rerun_grep()
        } else {
            effect
        };
        let Effect::Picker(mut request) = effect? else {
            return None;
        };
        request.anchors = Some(Box::new(last.anchors));
        Some(Effect::Picker(request))
    }
}
