//! A cached document-symbol outline is display-only; it never changes navigation.
use super::Workspace;
use crate::{
    document::Splice,
    editing::Mode,
    lsp::{Source, SymbolOutline, SymbolScope},
};
use std::path::Path;

impl Workspace {
    pub fn breadcrumb_target(&self) -> Option<(&Path, u64)> {
        let path = self.document.path()?;
        let revision = self.document.revision();
        (!self.symbol_outline.as_ref().is_some_and(|outline| {
            outline.document == self.active_document_id()
                && outline.path == path
                && outline.revision == revision
        }))
        .then_some((path, revision))
    }

    pub fn breadcrumb_source(&self) -> Option<Source> {
        Source::from_document(&self.document)
    }

    pub fn finish_symbol_outline(&mut self, outline: SymbolOutline) {
        if outline.document == self.active_document_id()
            && self.document.path() == Some(outline.path.as_path())
            && self.document.revision() == outline.revision
        {
            self.symbol_outline = Some(outline);
        }
    }

    pub(crate) fn breadcrumbs(&self) -> Vec<&SymbolScope> {
        let Some(outline) = self.symbol_outline.as_ref().filter(|outline| {
            outline.document == self.active_document_id()
                && self.document.path() == Some(outline.path.as_path())
                && (outline.revision == self.document.revision()
                    || self.modal.mode() == Mode::Insert)
        }) else {
            return Vec::new();
        };
        let Some(edits) = self.document.edits_since(outline.revision) else {
            return Vec::new();
        };
        // Project the current caret onto the analyzed text. Inserted bytes refer to
        // their original insertion point, and may only use scopes verified below.
        let mut offset = self.view.cursor;
        for edit in edits.clone().rev() {
            if offset >= edit.start {
                offset = if offset < edit.start + edit.inserted {
                    edit.start
                } else {
                    offset - edit.inserted + edit.removed
                };
            }
        }
        let mut path = Vec::new();
        let mut children = outline.roots.as_slice();
        while let Some(scope) = children
            .iter()
            .filter(|scope| scope.bytes.contains(&offset))
            .min_by_key(|scope| scope.bytes.len())
        {
            if !scope_survives(scope, edits.clone()) {
                break;
            }
            path.push(scope);
            children = &scope.children;
        }
        path
    }
}

fn scope_survives(scope: &SymbolScope, edits: impl Iterator<Item = Splice>) -> bool {
    let mut start = scope.bytes.start;
    let mut name_end = scope.name_end;
    let mut end = scope.bytes.end;
    for edit in edits {
        if edit.start >= end {
            continue;
        }
        let removed_end = edit.start + edit.removed;
        if edit.start < start && removed_end <= start {
            start = start - edit.removed + edit.inserted;
            name_end = name_end - edit.removed + edit.inserted;
            end = end - edit.removed + edit.inserted;
        } else if edit.start > name_end && removed_end < end {
            end = end - edit.removed + edit.inserted;
        } else {
            // Don't retain a label across a spelling change, declaration edit,
            // or a replacement crossing the symbol's recorded boundary.
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editing::Input;

    #[test]
    fn outline_tracks_caret_and_rejects_stale_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scope.rs");
        std::fs::write(&path, "mod outer {\nfn inner() { body }\n}\noutside\n").unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        let outline_path = workspace.document.path().unwrap().to_owned();
        let document = workspace.active_document_id();
        let outline = |revision| SymbolOutline {
            document,
            revision,
            path: outline_path.clone(),
            roots: vec![SymbolScope {
                name: "outer".into(),
                kind: 2,
                bytes: 0..33,
                name_end: 9,
                children: vec![SymbolScope {
                    name: "inner".into(),
                    kind: 12,
                    bytes: 12..31,
                    name_end: 20,
                    children: Vec::new(),
                }],
            }],
        };
        let label = |w: &Workspace| {
            w.breadcrumbs()
                .into_iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
        };
        workspace.finish_symbol_outline(outline(workspace.document.revision()));
        assert_eq!(label(&workspace), ["outer"]);
        workspace.view.cursor = 25;
        assert_eq!(label(&workspace), ["outer", "inner"]);
        workspace.handle(Input::Char('i'));
        workspace.handle(Input::Char('x'));
        assert_eq!(label(&workspace), ["outer", "inner"]);
        workspace.handle(Input::Escape);
        assert!(label(&workspace).is_empty());
        workspace.finish_symbol_outline(outline(workspace.document.revision() - 1));
        assert!(label(&workspace).is_empty());
        workspace.finish_symbol_outline(outline(workspace.document.revision()));
        workspace.view.cursor = 35;
        assert!(label(&workspace).is_empty());
    }
}
