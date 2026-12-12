//! A file picker inserts into its invoking editor, never into its own query.
use super::{LastPicker, Picker, Source, Target, Workspace};
use crate::{
    document::Transaction,
    workspace::{InputOwner, Mode, completion::inserted_path, lookups::Origin},
};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

#[derive(PartialEq, Eq)]
pub(super) struct PathOrigin {
    caret: Origin,
    base: Option<PathBuf>,
    pi_generation: Option<u64>,
}

impl Picker {
    fn selected_file_path(&self) -> Option<Cow<'_, Path>> {
        match self.target(self.selection())? {
            Target::Path { root, relative } => Some(Cow::Owned(root.join(relative))),
            Target::SavedPath(path) | Target::ChangedPath { path, .. } => Some(Cow::Borrowed(path)),
            _ => None,
        }
    }
}

impl Workspace {
    fn path_insertion_point(&self) -> Option<PathOrigin> {
        if self.modal.mode() != Mode::Normal || self.document.read_only_reason().is_some() {
            return None;
        }
        let pi_generation = if self.document.is_pi_draft() {
            Some(self.attached_pi_generation()?)
        } else {
            None
        };
        Some(PathOrigin {
            caret: self.lookup_origin(),
            base: self.editor_path_base().map(Path::to_path_buf),
            pi_generation,
        })
    }

    pub(super) fn path_insertion_origin(&self, source: Source) -> Option<PathOrigin> {
        if source.offers_path_insertion() && self.input_owner() == InputOwner::Editor {
            self.path_insertion_point()
        } else {
            None
        }
    }

    pub(super) fn picker_path_can_land(&self, picker: &Picker) -> bool {
        picker.marked.is_empty()
            && picker.selected_file_path().is_some()
            && picker.path_origin.is_some()
            && picker.path_origin == self.path_insertion_point()
    }

    pub(super) fn insert_picker_path(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        if !picker.marked.is_empty() {
            self.message = "Clear marks before inserting a single path (Ctrl-z)".into();
            return;
        }
        let Some(path) = picker.selected_file_path() else {
            self.message = "Select a file path to insert".into();
            return;
        };
        let Some(origin) = &picker.path_origin else {
            self.message = "Open the file picker from an editable buffer to insert a path".into();
            return;
        };
        if Some(origin) != self.path_insertion_point().as_ref() {
            self.message = "Original caret or buffer changed; reopen the file picker".into();
            return;
        }
        let at = self.view.cursor;
        let Some(text) = inserted_path(&path, origin.base.as_deref(), &self.document, at) else {
            self.message = "Selected path cannot be inserted as plain text".into();
            return;
        };
        let picker = self.picker.take();
        let after = at + text.len();
        if self.input_owner() != InputOwner::Editor {
            self.message = "Original editor no longer has focus; reopen the file picker".into();
        } else if self.apply_edits(Transaction::replace(at..at, text), after) {
            self.last_picker = picker.as_ref().and_then(LastPicker::capture);
            self.prepare_active_viewport();
            return;
        }
        self.picker = picker;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::Document,
        editing::{
            Command, Input,
            panes::{Axis, PaneCommand, PiCommand},
        },
        workspace::{
            Effect,
            pi::{PiEvent, PiRequest, PiUpdate},
        },
    };
    use std::{fs, process::Command as Process};

    const INSERT: Input = Input::Control('y');

    fn complete_picker(w: &mut Workspace, mut effect: Option<Effect>) {
        while let Some(effect_now) = effect {
            let Effect::Picker(request) = effect_now else {
                panic!("expected picker work");
            };
            effect = w.finish_picker(request.run());
        }
    }

    #[test]
    fn sf_inserts_one_path_at_the_original_caret_without_opening_it() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Process::new("git")
                .args(["init", "-q"])
                .current_dir(root.path())
                .status()
                .unwrap()
                .success()
        );
        let origin = root.path().join("origin.txt");
        fs::write(&origin, "()").unwrap();
        fs::write(root.path().join("target.txt"), "not inserted").unwrap();
        let mut w = Workspace::open(&origin).unwrap();
        let original_view = (w.active_document_id(), w.active_pane());
        w.handle(Input::Char('l'));
        w.handle(Input::Char('s'));
        let discovery = w.handle(Input::Char('f'));
        assert!(!w.picker_accepts_synchronously(&INSERT));
        assert!(w.handle(INSERT).is_none());
        complete_picker(&mut w, discovery);
        assert_eq!(w.document.line(0), "()"); // No delayed insertion.
        assert_eq!(w.picker().unwrap().label(0), Some("origin.txt"));
        w.handle(Input::Tab);
        assert_eq!(w.picker().unwrap().marked_count(), 1);
        assert!(!w.picker_accepts_synchronously(&INSERT));
        assert!(w.handle(INSERT).is_none());
        assert_eq!(w.document.line(0), "()");
        w.handle(Input::Control('z'));
        assert_eq!(
            w.picker().unwrap().label(w.picker().unwrap().selection()),
            Some("target.txt")
        );
        assert!(w.picker_accepts_synchronously(&INSERT));
        assert!(w.handle(INSERT).is_none());
        assert!(w.picker().is_none());
        assert_eq!((w.active_document_id(), w.active_pane()), original_view);
        assert_eq!(w.document.line(0), "(./target.txt)");
        assert_eq!(fs::read_to_string(origin).unwrap(), "()");
        w.handle(Input::Char('u'));
        assert_eq!(w.document.line(0), "()");
        assert_eq!(w.view.cursor, 1);
    }

    #[test]
    fn a_changed_origin_revision_or_window_leaves_the_picker_and_document_intact() {
        let root = tempfile::tempdir().unwrap();
        let origin = root.path().join("origin.txt");
        fs::write(&origin, "origin").unwrap();
        for change_window in [false, true] {
            let mut w = Workspace::open(&origin).unwrap();
            w.layout_panes(100, 25);
            let effect = w.start_filesystem_picker();
            complete_picker(&mut w, effect);
            if change_window {
                let pane = w.active_pane();
                // A normal focus change dismisses the picker. Simulate an old
                // overlay resurfacing after the same buffer opens in a new pane.
                let stale = w.picker.take();
                w.execute(Command::Pane(PaneCommand::Split(Axis::Rows)));
                assert_ne!(w.active_pane(), pane);
                w.picker = stale;
            } else {
                assert!(w.apply_edits(Transaction::replace(3..6, "!"), 0));
            }
            let before = w.document.line(0);
            assert!(!w.picker_accepts_synchronously(&INSERT));
            assert!(w.handle(INSERT).is_none());
            assert!(w.picker().is_some());
            assert_eq!(w.document.line(0), before);
            assert!(w.message.contains("Original caret or buffer changed"));
        }
    }

    fn complete_marker(w: &mut Workspace, expected: &str) {
        w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Prompt)));
        assert!(w.document.is_pi_draft());
        assert!(w.handle(Input::Char('.')).is_none());
        let Some(Effect::PathCompletion(path)) = w.handle(Input::Char('/')) else {
            panic!("expected path completion in the draft");
        };
        w.finish_completion(path.run());
        let view = w.completion_view().unwrap();
        assert_eq!(view.items.len(), 1);
        assert_eq!(view.items[0].label, expected);
        w.handle(Input::Escape);
        w.handle(Input::Char('u'));
    }

    #[test]
    fn resumed_and_fresh_pi_drafts_use_the_logical_cwd_without_repinning_den() {
        let launch = tempfile::tempdir().unwrap();
        let checkout = tempfile::tempdir().unwrap();
        let storage = tempfile::tempdir().unwrap();
        fs::write(launch.path().join("only-a.txt"), "").unwrap();
        fs::write(checkout.path().join("only-b.txt"), "").unwrap();
        let saved = storage.path().join("saved.jsonl");
        let mut w = Workspace::new(Document::from_text(""));
        w.layout_panes(100, 25);
        w.set_project_root(Some(launch.path().to_owned()));
        let open = |path: &Path| {
            Command::Pane(PaneCommand::Pi(PiCommand::Open(Some(
                path.to_str().unwrap().to_owned(),
            ))))
        };
        let Some(Effect::Pi(PiRequest::Open {
            generation,
            directory,
            ..
        })) = w.execute(open(&saved))
        else {
            panic!("expected a local Pi resume request");
        };
        assert_eq!(directory, launch.path());
        assert_eq!(w.editor_path_base(), None);
        for event in [
            PiEvent::SessionWorkingDirectory(checkout.path().to_owned()),
            PiEvent::SessionFile(saved.clone()),
            PiEvent::Ready,
        ] {
            w.finish_pi(PiUpdate { generation, event });
        }

        w.execute(Command::Pane(PaneCommand::Pi(PiCommand::SessionInfo)));
        assert!(
            w.document
                .snapshot()
                .to_string()
                .contains(&format!("Working directory: {}", checkout.path().display()))
        );
        complete_marker(&mut w, "only-b.txt");

        // Den's file discovery still starts in A. Paths from A must be
        // inserted absolutely so that Pi does not interpret them under B.
        let effect = w.start_filesystem_picker();
        complete_picker(&mut w, effect);
        assert_eq!(w.picker().unwrap().label(0), Some("only-a.txt"));
        w.handle(INSERT);
        assert_eq!(
            w.document.line(0),
            launch.path().join("only-a.txt").to_str().unwrap()
        );
        w.handle(Input::Char('u'));

        w.set_project_root(Some(checkout.path().to_owned()));
        let effect = w.start_filesystem_picker();
        complete_picker(&mut w, effect);
        w.handle(INSERT);
        assert_eq!(w.document.line(0), "./only-b.txt");
        w.handle(Input::Char('u'));
        w.set_project_root(Some(launch.path().to_owned()));

        assert!(matches!(
            w.execute(Command::Pane(PaneCommand::Pi(PiCommand::New))),
            Some(Effect::Pi(PiRequest::Control(_)))
        ));
        for event in [
            PiEvent::FreshSession {
                previous_file: Some(saved),
            },
            PiEvent::SessionFile(storage.path().join("prospective.jsonl")),
            PiEvent::Ready,
        ] {
            w.finish_pi(PiUpdate { generation, event });
        }
        complete_marker(&mut w, "only-b.txt");

        let Some(Effect::Pi(PiRequest::Switch(target))) =
            w.execute(open(&storage.path().join("other.jsonl")))
        else {
            panic!("expected a switch back");
        };
        let Some(PiRequest::Open {
            generation: next, ..
        }) = w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SwitchClosed(target),
        })
        else {
            panic!("expected the new attachment");
        };
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SessionWorkingDirectory(checkout.path().to_owned()),
        });
        assert_eq!(w.attached_pi_directory(), None);
        for event in [
            PiEvent::SessionWorkingDirectory(launch.path().to_owned()),
            PiEvent::Ready,
        ] {
            w.finish_pi(PiUpdate {
                generation: next,
                event,
            });
        }
        complete_marker(&mut w, "only-a.txt");
        assert_eq!(w.pinned_project(), Some(launch.path()));
    }

    #[test]
    fn pi_paths_use_the_attached_cwd_not_a_new_project_pin() {
        let cwd = tempfile::tempdir().unwrap();
        fs::write(cwd.path().join("project-file.txt"), "not sent").unwrap();
        let other = tempfile::tempdir().unwrap();
        let external = other.path().join("external-file.txt");
        fs::write(&external, "also not sent").unwrap();
        let mut w = Workspace::new(Document::from_text(""));
        w.layout_panes(100, 25);
        w.set_project_root(Some(cwd.path().to_owned()));
        let Some(Effect::Pi(PiRequest::Open { generation, .. })) =
            w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Open(None))))
        else {
            panic!("expected a local Pi launch request; no process is actually started");
        };
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Ready,
        });
        w.set_project_root(Some(other.path().to_owned()));
        w.execute(Command::Pane(PaneCommand::Pi(PiCommand::Prompt)));
        assert!(w.document.is_pi_draft());
        w.handle(Input::Char('.'));
        let Some(Effect::PathCompletion(path)) = w.handle(Input::Char('/')) else {
            panic!("expected path completion in the draft");
        };
        w.finish_completion(path.run());
        assert_eq!(
            w.completion_view().unwrap().items[0].label,
            "project-file.txt"
        );
        assert!(w.handle(Input::Tab).is_none());
        w.handle(Input::Escape);
        assert_eq!(w.document.line(0), "./project-file.txt");
        w.handle(Input::Char('u'));
        let draft = w.active_document_id();
        let effect = w.start_filesystem_picker();
        complete_picker(&mut w, effect);
        assert!(w.handle(INSERT).is_none());
        assert_eq!(w.active_document_id(), draft);
        assert_eq!(
            w.document.line(0),
            external.canonicalize().unwrap().to_str().unwrap()
        );
        w.handle(Input::Char('u'));

        let effect = w.start_filesystem_picker();
        complete_picker(&mut w, effect);
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::Ended(None),
        });
        assert!(!w.picker_accepts_synchronously(&INSERT));
        assert!(w.handle(INSERT).is_none());
        assert_eq!(w.active_document_id(), draft);
        assert!(w.document.is_empty());
    }
}
