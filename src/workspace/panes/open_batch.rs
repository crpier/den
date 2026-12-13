//! Load marked picker rows together before changing the layout or buffer list.
use super::{
    Document, DocumentId, Effect, OpenDocument, OpenIntent, OpenResult, OpenSource, ResolvedOpen,
    Workspace,
};
use crate::{editing::panes::Axis, workspace::picker::Target};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(in crate::workspace) const MAX_MARKED_OPEN: usize = 64;
const MAX_NEW_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct OpenBatch {
    targets: Vec<BufferTarget>,
    known: BTreeMap<PathBuf, DocumentId>,
    canceled: Arc<AtomicBool>,
}

enum BufferTarget {
    File(PathBuf),
    Existing(DocumentId),
}

impl OpenBatch {
    pub(super) fn read(self, history: Option<&Path>) -> io::Result<ResolvedOpen> {
        let mut seen_paths = BTreeSet::new();
        let mut seen_buffers = BTreeSet::new();
        let mut remaining = MAX_NEW_BYTES;
        let mut opened = Vec::new();
        for target in self.targets {
            if self.canceled.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Open canceled"));
            }
            let id = match target {
                BufferTarget::Existing(id) => id,
                BufferTarget::File(path) => {
                    let resolved = path.canonicalize().map_err(|err| file_error(&path, err))?;
                    if !seen_paths.insert(resolved.clone()) {
                        continue;
                    }
                    if let Some(&id) = self.known.get(&resolved) {
                        id
                    } else {
                        let doc = Document::open_bounded(resolved, history, remaining)
                            .map_err(|err| file_error(&path, err))?;
                        remaining -= doc.len();
                        opened.push(OpenResult::Loaded(Box::new(doc)));
                        continue;
                    }
                }
            };
            if seen_buffers.insert(id) {
                opened.push(OpenResult::Existing(id));
            }
        }
        let mut documents = opened.into_iter();
        let primary = documents
            .next()
            .ok_or_else(|| io::Error::other("No selected buffers"))?;
        Ok(ResolvedOpen {
            primary,
            others: documents.collect(),
        })
    }
}

fn file_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

impl Workspace {
    pub(in crate::workspace) fn request_picker_batch<'a>(
        &mut self,
        rows: impl Iterator<Item = (usize, &'a Target)>,
        split: Option<Axis>,
        quickfix: bool,
    ) -> Option<Effect> {
        let mut targets = Vec::new();
        let mut first = None;
        for (index, target) in rows {
            if targets.len() >= MAX_MARKED_OPEN {
                self.message = format!("Open at most {MAX_MARKED_OPEN} marked rows at a time");
                return None;
            }
            let Some((buffer, intent)) = self.picker_buffer_target(target) else {
                self.message = "A selected location is no longer available".into();
                return None;
            };
            if let BufferTarget::Existing(id) = buffer
                && let Err(message) = self.reusable_item(id)
            {
                self.message = match self.item_placement(id) {
                    Some(super::Placement::ExistingWindowOnly) => {
                        "Cannot batch-open a Git comparison; clear marks to focus it with Enter"
                    }
                    _ => message,
                }
                .into();
                return None;
            }
            if first.is_none() {
                first = Some(if quickfix {
                    let OpenIntent::At(position) = intent else {
                        return None;
                    };
                    OpenIntent::Quickfix {
                        position,
                        index,
                        generation: self.panes.tabs.layout.quickfix.generation,
                        destination: None,
                    }
                } else if let Target::Grep(hit) = target {
                    OpenIntent::Grep(hit.clone())
                } else {
                    intent
                });
            }
            targets.push(buffer);
        }
        let id = self.begin_open(split, first?)?;
        self.guard_picker_open();
        let canceled = Arc::new(AtomicBool::new(false));
        if let Some(pending) = &mut self.panes.opening {
            pending.batch_cancel = Some(canceled.clone());
        }
        let known = self
            .open_documents()
            .filter_map(|(id, doc)| Some((doc.path()?.to_owned(), id)))
            .collect();
        Some(Effect::Open(OpenDocument {
            id,
            source: OpenSource::Batch(OpenBatch {
                targets,
                known,
                canceled,
            }),
        }))
    }

    fn picker_buffer_target(&self, target: &Target) -> Option<(BufferTarget, OpenIntent)> {
        let file = |path| (BufferTarget::File(path), OpenIntent::Existing);
        Some(match target {
            Target::Path { root, relative } => file(root.join(relative)),
            Target::SavedPath(path) | Target::ChangedPath { path, .. } => file(path.clone()),
            Target::Document { id, .. } => {
                self.document_by_id(*id)?;
                (BufferTarget::Existing(*id), OpenIntent::Existing)
            }
            Target::Diagnostic {
                document,
                revision,
                issue,
                ..
            } => {
                let doc = self.document_by_id(*document)?;
                if doc.revision() != *revision || !doc.diagnostics().contains(issue) {
                    return None;
                }
                let line = doc.line_of(issue.range.start);
                (
                    BufferTarget::Existing(*document),
                    OpenIntent::At((line, issue.range.start - doc.line_start(line))),
                )
            }
            Target::Grep(hit) => (
                BufferTarget::File(hit.path()),
                OpenIntent::At(hit.position()),
            ),
            Target::Pinned(location) => (
                BufferTarget::File(location.path.clone()),
                OpenIntent::At(location.at),
            ),
            Target::Lookup(hit) => {
                let (origin, kind) = self.lookups.picker_origin?;
                if self.lookup_origin() != origin
                    || hit.revision.is_some_and(|revision| {
                        self.open_documents().any(|(_, doc)| {
                            doc.path() == Some(hit.path.as_path()) && doc.revision() != revision
                        })
                    })
                {
                    return None;
                }
                (
                    BufferTarget::File(hit.path.clone()),
                    OpenIntent::Lookup {
                        origin,
                        kind,
                        revision: hit.revision,
                        position: (hit.line, hit.column),
                    },
                )
            }
            Target::Branch { .. }
            | Target::Keybinding(..)
            | Target::Project(_)
            | Target::PiModel { .. }
            | Target::PiThinking { .. }
            | Target::Nest { .. }
            | Target::PiSession { .. }
            | Target::PiChoice(_)
            | Target::PiCommand { .. }
            | Target::PiExchange(_)
            | Target::MarkdownHeading { .. }
            | Target::Register(_)
            | Target::Exploration(_) => return None,
        })
    }
}
