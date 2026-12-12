//! Keep the editable plan independent of which directories are expanded.
use super::{
    BTreeMap, BTreeSet, Creation, Document, Entry, Explorer, Kind, MAX_CHANGES, MAX_DEPTH,
    MAX_ROWS, Transaction, Workspace,
};

impl Explorer {
    // Rebuild a clean baseline, then replay each pending row as one undoable
    // operation. New rows must not exist in the baseline, even after a partial apply.
    pub(super) fn project_draft(&self, draft: Vec<String>) -> Document {
        let baseline = self
            .rows
            .iter()
            .filter(|row| !matches!(row.kind, Kind::New(_)))
            .map(|row| row.prefix() + &row.name)
            .collect::<Vec<_>>()
            .join("\n");
        let mut doc = Document::from_text(&baseline);
        for (index, (row, line)) in self.rows.iter().zip(draft).enumerate() {
            let (range, text, cursor) = if matches!(row.kind, Kind::New(_)) {
                insertion(&doc, index, line, row.prefix_len())
            } else {
                if line == row.prefix() + &row.name {
                    continue;
                }
                let start = doc.line_start(index);
                (start..doc.line_end(index), line, start + row.prefix_len())
            };
            doc.apply(
                Transaction::replace(range.clone(), text),
                range.start,
                cursor,
            )
            .expect("draft replaces one existing row or inserts at a row boundary");
        }
        doc
    }

    fn carry_draft(&mut self, old: &Explorer, doc: &Document) -> Result<Document, &'static str> {
        if self.root != old.root {
            return Err("Explorer root changed");
        }
        let mut files = BTreeMap::new();
        let mut additions = BTreeMap::new();
        let mut ancestors = BTreeSet::new();
        let mut count = 0;
        for (index, entry) in old.rows.iter().enumerate() {
            let line = doc.line(index);
            let parent = match entry.kind {
                Kind::New(_) => {
                    additions
                        .entry(entry.path.clone())
                        .or_insert_with(Vec::new)
                        .push((entry.clone(), line));
                    &entry.path
                }
                Kind::File(_) if line != entry.prefix() + &entry.name => {
                    files.insert(entry.path.clone(), (entry.clone(), line));
                    entry.path.parent().ok_or("Missing file parent")?
                }
                _ => continue,
            };
            count += 1;
            if count > MAX_CHANGES {
                return Err("Too many pending changes");
            }
            ancestors.extend(
                parent
                    .ancestors()
                    .take_while(|path| *path != old.root)
                    .map(ToOwned::to_owned),
            );
        }
        // Keep only the pending descendants and their ancestors pinned under
        // collapsed folders. Never replace a draft's original file identity
        // with one from the new scan, even if the same name still exists.
        let visible: BTreeMap<_, _> = self
            .rows
            .iter()
            .map(|row| (row.path.as_path(), &row.kind))
            .collect();
        for entry in &old.rows {
            if matches!(entry.kind, Kind::New(_)) {
                continue;
            }
            let directory = ancestors.contains(&entry.path);
            if !directory && !files.contains_key(&entry.path) {
                continue;
            }
            if let Some(kind) = visible.get(entry.path.as_path()) {
                if matches!(kind, Kind::Directory { .. }) != directory {
                    return Err("Entry type changed");
                }
                continue;
            }
            let parent = entry.path.parent().ok_or("Missing file parent")?;
            if parent == self.root
                || matches!(
                    visible.get(parent),
                    Some(Kind::Directory { expanded: true })
                )
            {
                return Err("Pending path disappeared");
            }
            let pinned = if let Some(file) = files.remove(&entry.path) {
                file
            } else {
                let mut row = entry.clone();
                row.kind = Kind::Directory { expanded: false };
                let line = row.prefix() + &row.name;
                (row, line)
            };
            additions.entry(parent.to_owned()).or_default().push(pinned);
        }
        if self.rows.len() + additions.values().map(Vec::len).sum::<usize>() > MAX_ROWS {
            return Err("Explorer row limit reached");
        }
        let mut stack: Vec<_> = std::mem::take(&mut self.rows)
            .into_iter()
            .rev()
            .map(|entry| {
                files.remove(&entry.path).unwrap_or_else(|| {
                    let line = entry.prefix() + &entry.name;
                    (entry, line)
                })
            })
            .collect();
        stack.extend(
            additions
                .remove(&self.root)
                .unwrap_or_default()
                .into_iter()
                .rev(),
        );
        let mut draft = Vec::new();
        while let Some((entry, line)) = stack.pop() {
            if matches!(entry.kind, Kind::Directory { .. })
                && let Some(children) = additions.remove(&entry.path)
            {
                stack.extend(children.into_iter().rev());
            }
            self.rows.push(entry);
            draft.push(line);
        }
        if !files.is_empty() || !additions.is_empty() {
            return Err("Pending path disappeared");
        }
        Ok(self.project_draft(draft))
    }
}

fn insertion(
    doc: &Document,
    row: usize,
    mut line: String,
    prefix: usize,
) -> (std::ops::Range<usize>, String, usize) {
    let at = doc.line_start(row);
    let mut cursor = at + prefix;
    if !doc.is_empty() {
        if at == doc.len() {
            line.insert(0, '\n');
            cursor += 1;
        } else {
            line.push('\n');
        }
    }
    (at..at, line, cursor)
}

impl Workspace {
    pub(super) fn browse_explorer(&mut self, mut next: Explorer, row: usize) {
        let old = &self.panes.explorers.items[&self.active_document_id()];
        let doc = if self.document.is_dirty() {
            match next.carry_draft(old, &self.document) {
                Ok(doc) => doc,
                Err(error) => {
                    self.message = format!("{error} · :w review · u undo");
                    return;
                }
            }
        } else {
            Document::from_text(&next.text())
        };
        let target = old
            .rows
            .get(row)
            .and_then(|entry| {
                next.rows.iter().position(|other| {
                    matches!(other.kind, Kind::Directory { .. }) && entry.path == other.path
                })
            })
            .unwrap_or(row);
        self.replace_explorer_listing(next, doc, target);
    }

    // Only the structural insertion above can introduce these protected
    // markers. Undo, redo and branch visits can remove or restore whole rows.
    pub(in crate::workspace) fn sync_explorer_history(&mut self) {
        self.panes.sync_explorer_history(&self.document);
    }
}

impl super::super::Panes {
    pub(in crate::workspace) fn sync_explorer_history(&mut self, document: &Document) {
        let id = self.document;
        let Some(explorer) = self.explorers.items.get_mut(&id) else {
            return;
        };
        explorer.followed = None;
        explorer
            .rows
            .retain(|entry| !matches!(entry.kind, Kind::New(_)));
        if document.is_empty() || explorer.rows.len() == document.line_count() {
            return;
        }
        for index in 0..document.line_count() {
            let line = document.line(index);
            let trimmed = line.trim_start_matches(' ');
            let kind = match trimmed.chars().next() {
                Some('+') => Creation::File,
                Some('⊞') => Creation::Directory,
                _ => continue,
            };
            let depth = (line.len() - trimmed.len()) / 2;
            let parent = explorer.rows[..index]
                .iter()
                .rev()
                .find(|row| row.depth < depth)
                .map_or(&explorer.root, |row| &row.path)
                .clone();
            explorer.rows.insert(
                index,
                Entry {
                    path: parent,
                    depth,
                    name: String::new(),
                    kind: Kind::New(kind),
                },
            );
        }
    }
}

impl crate::workspace::modal_target::Editor<'_> {
    pub(in crate::workspace) fn new_explorer_entry(&mut self, directory: bool) {
        let index = self.cursor_line();
        let Some(panes) = self.panes.as_deref() else {
            return;
        };
        let id = panes.document;
        let Some(explorer) = panes.explorers.items.get(&id) else {
            return;
        };
        let (parent, depth, at) = match explorer.rows.get(index) {
            Some(row) => match row.kind {
                Kind::Directory { .. } => (row.path.clone(), row.depth + 1, index + 1),
                Kind::File(_) => (row.path.with_file_name(""), row.depth, index + 1),
                Kind::New(_) => (row.path.clone(), row.depth, index + 1),
            },
            None => (explorer.root.clone(), 0, 0),
        };
        if depth > MAX_DEPTH
            || explorer.rows.len() >= MAX_ROWS
            || explorer
                .rows
                .iter()
                .filter(|entry| matches!(entry.kind, Kind::New(_)))
                .count()
                >= MAX_CHANGES
        {
            *self.message = "Explorer limit reached · :w review · u undo".into();
            self.modal.reject_insert_body();
            return;
        }
        let kind = if directory {
            Creation::Directory
        } else {
            Creation::File
        };
        let entry = Entry {
            path: parent,
            name: String::new(),
            depth,
            kind: Kind::New(kind),
        };
        let (range, text, cursor) =
            insertion(self.document, at, entry.prefix(), entry.prefix_len());
        self.begin_insert();
        let panes = self.panes.as_deref_mut().expect("existing Explorer pane");
        let explorer = panes
            .explorers
            .items
            .get_mut(&id)
            .expect("active Explorer listing");
        explorer.followed = None;
        explorer.rows.insert(at, entry);
        panes.explorers.marking = true;
        let changed = self.apply_edits(Transaction::replace(range, text), cursor);
        let panes = self.panes.as_deref_mut().expect("existing Explorer pane");
        if !changed {
            panes
                .explorers
                .items
                .get_mut(&id)
                .expect("active Explorer listing")
                .rows
                .remove(at);
        }
        panes.explorers.marking = false;
    }
}
