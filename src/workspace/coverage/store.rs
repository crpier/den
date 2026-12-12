//! Versioned exploration data. The store contains identities and visit ranges,
//! not source text or an instruction to reactivate collection on startup.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    Coverage, FileCoverage, MAX_EXPLICIT_FILES, MAX_SETS, Scope, Workspace, diff, unverified_review,
};
use crate::workspace::git::viewer::ReviewSpec;

const VERSION: u32 = 1;
const MAX_ENTRIES: usize = 8192;

#[derive(Serialize, Deserialize)]
pub struct CoverageState {
    version: u32,
    sets: Vec<StoredSet>,
}

impl Default for CoverageState {
    fn default() -> Self {
        Self {
            version: VERSION,
            sets: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct CoverageChanges {
    created: Vec<StoredSet>,
    updated: Vec<StoredSet>,
    deleted: BTreeSet<u64>,
}

#[derive(Serialize, Deserialize)]
struct StoredSet {
    id: u64,
    root: OsString,
    scope: Scope,
    files: Vec<(OsString, FileCoverage)>,
    excluded: Vec<OsString>,
    paths: Vec<OsString>,
    ready: bool,
    counterpart: Option<Vec<(OsString, diff::Rows)>>,
}

impl CoverageState {
    pub fn valid(&self) -> bool {
        self.version == VERSION
            && self.sets.len() <= MAX_SETS
            && self
                .sets
                .iter()
                .map(|set| set.id)
                .collect::<BTreeSet<_>>()
                .len()
                == self.sets.len()
            && self.sets.iter().all(StoredSet::valid)
    }
}

impl CoverageChanges {
    pub fn is_empty(&self) -> bool {
        self.created.is_empty() && self.updated.is_empty() && self.deleted.is_empty()
    }

    pub fn apply(self, state: &mut CoverageState) {
        let mut sets: BTreeMap<_, _> = std::mem::take(&mut state.sets)
            .into_iter()
            .filter(|set| set.verified() && !self.deleted.contains(&set.id))
            .map(|set| (set.id, set))
            .collect();
        for entry in self.updated {
            // A stale process's exit must not resurrect a deleted set.
            if let Some(set) = sets.get_mut(&entry.id) {
                *set = entry;
            }
        }
        for set in self.created {
            sets.entry(set.id).or_insert(set);
        }
        state.sets = sets.into_values().collect();
    }
}

fn paths<T>(entries: BTreeMap<PathBuf, T>) -> Vec<(OsString, T)> {
    entries
        .into_iter()
        .map(|(path, value)| (path.into_os_string(), value))
        .collect()
}

fn restore_paths<T>(entries: Vec<(OsString, T)>) -> BTreeMap<PathBuf, T> {
    entries
        .into_iter()
        .map(|(path, value)| (path.into(), value))
        .collect()
}

impl StoredSet {
    fn verified(&self) -> bool {
        self.ready || !matches!(self.scope, Scope::Diff(_))
    }

    fn from_set(set: Coverage) -> Self {
        Self {
            id: set.id,
            root: set.root.into_os_string(),
            scope: set.scope,
            files: paths(set.files),
            excluded: set
                .excluded
                .into_iter()
                .map(PathBuf::into_os_string)
                .collect(),
            paths: set.paths.into_iter().map(PathBuf::into_os_string).collect(),
            ready: set.ready,
            counterpart: set.counterpart.map(paths),
        }
    }

    fn into_set(self) -> Coverage {
        let mut paths: Vec<PathBuf> = self.paths.into_iter().map(PathBuf::from).collect();
        paths.sort_unstable();
        paths.dedup();
        Coverage {
            id: self.id,
            root: self.root.into(),
            scope: self.scope,
            files: restore_paths(self.files),
            excluded: self.excluded.into_iter().map(PathBuf::from).collect(),
            paths,
            ready: self.ready,
            requested: false,
            generation: 0,
            due: None,
            signature: None,
            counterpart: self.counterpart.map(restore_paths),
            counterpart_signature: None,
        }
    }

    fn valid(&self) -> bool {
        let valid_path = |path: &OsString| {
            let bytes = path.as_encoded_bytes();
            bytes.len() <= 4096 && !bytes.contains(&0) && Path::new(path).is_absolute()
        };
        let is_diff = matches!(self.scope, Scope::Diff(_));
        valid_path(&self.root)
            && self.files.len() <= MAX_ENTRIES
            && self.excluded.len() <= MAX_ENTRIES
            && self.paths.len() <= MAX_EXPLICIT_FILES
            && self.files.iter().all(|(path, file)| {
                valid_path(path) && file.rows().is_some() == is_diff && file.valid()
            })
            && self.excluded.iter().chain(&self.paths).all(valid_path)
            && self.counterpart.as_ref().is_none_or(|rows| {
                matches!(
                    self.scope,
                    Scope::Diff(ReviewSpec::Staged | ReviewSpec::Unstaged)
                ) && rows.len() <= MAX_ENTRIES
                    && rows.iter().all(|(path, _)| valid_path(path))
            })
            && match &self.scope {
                Scope::Diff(ReviewSpec::Commit(oid)) => {
                    self.ready
                        && matches!(oid.len(), 40 | 64)
                        && oid.bytes().all(|b| b.is_ascii_hexdigit())
                }
                Scope::Diff(ReviewSpec::Compare(spec)) => spec.len() <= 4096,
                _ => true,
            }
    }
}

impl Workspace {
    pub fn restore_coverage_state(&mut self, state: CoverageState) {
        if state.valid() {
            self.explorations
                .sets
                .extend(state.sets.into_iter().filter_map(|set| {
                    // Older runs could save a comparison before validating its refs.
                    set.verified().then(|| (set.id, set.into_set()))
                }));
        }
    }

    pub fn take_coverage_changes(&mut self) -> CoverageChanges {
        self.sync_coverage();
        let mut changes = CoverageChanges {
            deleted: std::mem::take(&mut self.explorations.deleted),
            ..Default::default()
        };
        for id in std::mem::take(&mut self.explorations.dirty) {
            if let Some(set) = self.explorations.sets.remove(&id)
                && !unverified_review(&set)
            {
                let was_created = self.explorations.created.remove(&id);
                let set = StoredSet::from_set(set);
                if was_created {
                    changes.created.push(set);
                } else {
                    changes.updated.push(set);
                }
            }
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_unscanned_comparisons_do_not_restore_as_paused_sets() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().to_owned();
        let mut valid = Coverage::new(1, root.clone(), Scope::Project, Vec::new());
        valid.ready = true;
        let unverified = Coverage::new(
            2,
            root,
            Scope::Diff(ReviewSpec::Compare("no-such-ref..HEAD".into())),
            Vec::new(),
        );
        let mut state = CoverageState {
            version: VERSION,
            sets: vec![StoredSet::from_set(valid), StoredSet::from_set(unverified)],
        };
        assert!(state.valid());
        let mut workspace = Workspace::new(crate::document::Document::from_text(""));
        workspace.restore_coverage_state(
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap(),
        );
        assert_eq!(
            workspace
                .coverage_sets()
                .map(|set| set.id)
                .collect::<Vec<_>>(),
            [1]
        );
        CoverageChanges::default().apply(&mut state);
        assert_eq!(state.sets.len(), 1);
        assert_eq!(state.sets[0].id, 1);
    }
}
