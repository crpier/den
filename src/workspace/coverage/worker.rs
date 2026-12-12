//! Snapshot requests carry a generation so stale work cannot undo exclusions,
//! resets, or a more recent refresh.
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crop::Rope;

use super::{
    Coverage, FileCoverage, MAX_SETS, ScannedFile, Scope, Stamp, Workspace, diff,
    eligible_document, source, unverified_review,
};
use crate::workspace::git::viewer::{ReviewSpec, review_files};

const INTERVAL: Duration = Duration::from_secs(3);

type ReviewFiles = BTreeMap<PathBuf, ReviewFile>;

struct Ticket {
    id: u64,
    generation: u64,
    requested: bool,
    peers: BTreeMap<u64, u64>,
}

pub struct CoverageScan {
    ticket: Ticket,
    scope: Scope,
    root: PathBuf,
    paths: Vec<PathBuf>,
    excluded: BTreeSet<PathBuf>,
    buffers: BTreeMap<PathBuf, Rope>,
}

pub struct CoverageScanReply {
    ticket: Ticket,
    result: Result<Snapshot, String>,
}

enum Snapshot {
    Source {
        files: BTreeMap<PathBuf, ScannedFile>,
        buffers: BTreeSet<PathBuf>,
    },
    Review {
        primary: Review,
        other: Option<Review>,
    },
}

struct Review {
    root: PathBuf,
    spec: ReviewSpec,
    signature: u64,
    files: ReviewFiles,
}

struct ReviewFile {
    rows: diff::Rows,
    hunk_ends: Vec<usize>,
}

type Transfers = BTreeMap<PathBuf, BTreeSet<usize>>;

impl Review {
    fn reconcile(&self, set: &mut Coverage) -> bool {
        if set.ready && set.signature == Some(self.signature) {
            return false;
        }
        let old = std::mem::take(&mut set.files);
        set.files = self
            .files
            .iter()
            .filter(|(path, _)| !excluded(path, &set.excluded))
            .map(|(path, rows)| {
                let mut file = FileCoverage::diff(rows.rows.clone(), rows.hunk_ends.clone());
                if let Some(previous) = old.get(path) {
                    file.carry_diff(previous);
                }
                (path.clone(), file)
            })
            .collect();
        set.root = self.root.clone();
        set.scope = Scope::Diff(self.spec.clone());
        set.signature = Some(self.signature);
        set.ready = true;
        true
    }

    fn record_as_counterpart(&self, set: &mut Coverage) -> bool {
        // A failed paired scan never implies that the old side was empty.
        if set.counterpart_signature == Some(self.signature) && set.counterpart.is_some() {
            return false;
        }
        set.counterpart_signature = Some(self.signature);
        set.counterpart = Some(
            self.files
                .iter()
                .map(|(path, file)| (path.clone(), file.rows.clone()))
                .collect(),
        );
        true
    }
}

fn counterpart(spec: &ReviewSpec) -> Option<ReviewSpec> {
    match spec {
        ReviewSpec::Unstaged => Some(ReviewSpec::Staged),
        ReviewSpec::Staged => Some(ReviewSpec::Unstaged),
        _ => None,
    }
}

impl CoverageScan {
    pub async fn run(self) -> CoverageScanReply {
        let Self {
            ticket,
            scope,
            root,
            paths,
            excluded,
            buffers,
        } = self;
        let result = if let Scope::Diff(spec) = scope {
            if let Some(other) = counterpart(&spec) {
                let (primary, other) = tokio::join!(
                    read_review(root.clone(), spec, buffers.clone()),
                    read_review(root, other, buffers)
                );
                primary.map(|primary| Snapshot::Review {
                    other: other.ok().filter(|other| other.root == primary.root),
                    primary,
                })
            } else {
                read_review(root, spec, buffers)
                    .await
                    .map(|primary| Snapshot::Review {
                        primary,
                        other: None,
                    })
            }
        } else {
            let buffered = buffers.keys().cloned().collect();
            source::scan(
                root,
                (scope == Scope::Files).then_some(paths),
                buffers,
                excluded,
            )
            .await
            .map(|files| Snapshot::Source {
                files,
                buffers: buffered,
            })
        };
        CoverageScanReply { ticket, result }
    }
}

async fn read_review(
    root: PathBuf,
    spec: ReviewSpec,
    buffers: BTreeMap<PathBuf, Rope>,
) -> Result<Review, String> {
    let (root, spec, files) = review_files(root, spec, buffers).await?;
    tokio::task::spawn_blocking(move || {
        // Include positions and context in the change signal for the viewer,
        // independent of the row identities used to carry progress forward.
        let mut signature = DefaultHasher::new();
        let files = files
            .into_iter()
            .filter_map(|(path, hunks)| {
                let rows = diff::Rows::new(&hunks);
                if rows.len() == 0 {
                    return None;
                }
                path.hash(&mut signature);
                hunks.len().hash(&mut signature);
                let mut end = 0;
                let mut hunk_ends = Vec::with_capacity(hunks.len());
                for hunk in &hunks {
                    let changed = hunk.old.len() + hunk.new.len();
                    if changed != 0 {
                        end += changed;
                        hunk_ends.push(end);
                    }
                    hunk.header.hash(&mut signature);
                    hunk.old_start.hash(&mut signature);
                    hunk.new_start.hash(&mut signature);
                    for context in [&hunk.before, &hunk.after] {
                        context.len().hash(&mut signature);
                        for row in context {
                            row.old_number.hash(&mut signature);
                            row.new_number.hash(&mut signature);
                            row.text.hash(&mut signature);
                        }
                    }
                    for side in [&hunk.old, &hunk.new] {
                        side.len().hash(&mut signature);
                        for row in side {
                            row.number.hash(&mut signature);
                            row.text.hash(&mut signature);
                            row.no_newline.hash(&mut signature);
                        }
                    }
                }
                Some((path, ReviewFile { rows, hunk_ends }))
            })
            .collect();
        Review {
            root,
            spec,
            files,
            signature: signature.finish(),
        }
    })
    .await
    .map_err(|error| format!("Exploration worker: {error}"))
}

impl Workspace {
    pub fn next_coverage_scan(&mut self, now: Instant) -> (Option<CoverageScan>, Option<Instant>) {
        let active = self.active_coverage();
        let due = active.and_then(|set| set.due);
        let set = active
            .filter(|set| set.requested || due.is_some_and(|at| at <= now))
            .or_else(|| self.explorations.sets.values().find(|set| set.requested));
        let Some(set) = set else { return (None, due) };
        let peers = if matches!(&set.scope, Scope::Diff(spec) if counterpart(spec).is_some()) {
            self.explorations
                .sets
                .values()
                .filter(|peer| {
                    peer.ready
                        && peer.id != set.id
                        && matches!(&peer.scope, Scope::Diff(spec) if counterpart(spec).is_some())
                })
                .map(|peer| (peer.id, peer.generation))
                .collect()
        } else {
            BTreeMap::new()
        };
        let buffers = self
            .open_documents()
            .filter_map(|(_, doc)| {
                let path = doc.path()?;
                let applies = match set.scope {
                    Scope::Files => set
                        .paths
                        .binary_search_by(|candidate| candidate.as_path().cmp(path))
                        .is_ok(),
                    Scope::Project => path.starts_with(&set.root),
                    Scope::Diff(_) => true, // The worker resolves the checkout root.
                };
                (applies && eligible_document(doc)).then(|| (path.to_owned(), doc.snapshot()))
            })
            .collect();
        let request = CoverageScan {
            ticket: Ticket {
                id: set.id,
                generation: set.generation,
                requested: set.requested,
                peers,
            },
            scope: set.scope.clone(),
            root: set.root.clone(),
            paths: set.paths.clone(),
            excluded: set.excluded.clone(),
            buffers,
        };
        if let Some(set) = self.explorations.sets.get_mut(&request.ticket.id) {
            set.requested = false;
            set.due = None;
        }
        (Some(request), None)
    }

    pub fn finish_coverage_scan(&mut self, reply: CoverageScanReply, now: Instant) {
        let CoverageScanReply { ticket, result } = reply;
        let Some(set) = self.explorations.sets.get_mut(&ticket.id) else {
            return;
        };
        if set.generation != ticket.generation {
            return;
        }
        if !matches!(set.scope, Scope::Diff(ReviewSpec::Commit(_))) || !set.ready {
            set.due = Some(now + INTERVAL);
        }
        let unverified = unverified_review(set);
        let mut refreshed_review = false;
        let active_before = self.active_coverage().map(Coverage::complete);
        match result {
            Ok(Snapshot::Source { files, buffers }) => {
                self.finish_coverage_source(ticket.id, files, &buffers)
            }
            Ok(Snapshot::Review { primary, other }) => {
                refreshed_review =
                    self.finish_coverage_review(&ticket, &primary, other.as_ref(), now);
                if self.explorations.active == Some(ticket.id) {
                    self.explorations.before_start = None;
                }
            }
            Err(error) => {
                if unverified {
                    self.reject_coverage_start(ticket.id, &error);
                } else if ticket.requested && self.explorations.active == Some(ticket.id) {
                    self.message = format!("Cannot refresh exploration: {error}");
                }
                return;
            }
        }
        if let Some((id, _)) = &self.explorations.open_after_scan
            && *id == ticket.id
            && let Some((id, origin)) = self.explorations.open_after_scan.take()
            && origin == self.coverage_location()
            && self.modal.is_idle_normal()
            && self.prompt.is_none()
            && self.picker.is_none()
            && !self.coverage_menu_open()
            && !self.command_opening()
            && let Some(set) = self.active_coverage().filter(|set| set.id == id)
            && let Scope::Diff(spec) = &set.scope
        {
            self.explorations.pending_open = Some((id, set.root.clone(), spec.clone()));
        }
        if refreshed_review || (ticket.requested && self.explorations.active == Some(ticket.id)) {
            self.refresh_coverage_diff();
        }
        if refreshed_review {
            self.fence_coverage();
        }
        if self.explorations.active == Some(ticket.id) && self.message == "Refreshing exploration…"
        {
            self.message = "Exploration refreshed".into();
        }
        self.clear_stale_coverage_feedback();
        let completed =
            active_before == Some(false) && self.active_coverage().is_some_and(Coverage::complete);
        self.notify_coverage_complete(completed);
    }

    fn finish_coverage_source(
        &mut self,
        id: u64,
        files: BTreeMap<PathBuf, ScannedFile>,
        buffers: &BTreeSet<PathBuf>,
    ) {
        self.sync_coverage();
        let mut sets = std::mem::take(&mut self.explorations.sets);
        if let Some(set) = sets.get_mut(&id) {
            let mut changed = !set.ready;
            let previous = set.files.len();
            set.files.retain(|path, _| files.contains_key(path));
            changed |= previous != set.files.len();
            let opened: BTreeMap<_, _> = self
                .open_documents()
                .filter_map(|(id, doc)| Some((doc.path()?, (id, doc))))
                .collect();
            for (path, scanned) in files {
                let current = opened.get(path.as_path()).copied();
                if current.is_some_and(|(_, doc)| !eligible_document(doc)) {
                    changed |= set.files.remove(&path).is_some();
                    continue;
                }
                match set.files.entry(path) {
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        // Prefer the live buffer. If it closed during this scan,
                        // the parked digest is newer than the worker's snapshot.
                        if current.is_none() && !buffers.contains(entry.key()) {
                            changed |= entry.get_mut().reconcile_source(scanned);
                        }
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let mut file = FileCoverage::source(scanned);
                        if let Some((id, doc)) = current {
                            file.sync(Stamp::new(id, doc), doc, || source::digest(&doc.snapshot()));
                        }
                        entry.insert(file);
                        changed = true;
                    }
                }
            }
            set.ready = true;
            if changed {
                self.explorations.dirty.insert(id);
            }
        }
        self.explorations.sets = sets;
    }

    fn finish_coverage_review(
        &mut self,
        ticket: &Ticket,
        primary: &Review,
        other: Option<&Review>,
        now: Instant,
    ) -> bool {
        let current = |set: &Coverage| {
            (set.id == ticket.id || ticket.peers.get(&set.id) == Some(&set.generation))
                && (set.id == ticket.id || set.root == primary.root)
        };
        let mut outgoing = BTreeMap::new();
        let mut incoming = BTreeMap::new();
        if let Some(other) = other {
            for set in self
                .explorations
                .sets
                .values()
                .filter(|set| current(set) && set.ready)
            {
                if set.scope == Scope::Diff(primary.spec.clone()) {
                    collect_transfer(set, &primary.files, &other.files, &mut outgoing);
                } else if set.scope == Scope::Diff(other.spec.clone()) {
                    collect_transfer(set, &other.files, &primary.files, &mut incoming);
                }
            }
        }
        let mut active_changed = false;
        for set in self
            .explorations
            .sets
            .values_mut()
            .filter(|set| current(set))
        {
            let (review, counterpart, transferred) =
                if set.id == ticket.id || set.scope == Scope::Diff(primary.spec.clone()) {
                    (primary, other, &incoming)
                } else if let Some(other) = other
                    && set.scope == Scope::Diff(other.spec.clone())
                {
                    (other, Some(primary), &outgoing)
                } else {
                    continue;
                };
            // Starting fresh or resetting discards the previous baseline.
            // Neither should import visits from changes observed in its first scan.
            let can_receive = set.ready && set.counterpart.is_some();
            let changed = review.reconcile(set);
            active_changed |= changed && self.explorations.active == Some(set.id);
            let marked = can_receive && apply_transfer(set, transferred);
            let baseline = counterpart.is_some_and(|other| other.record_as_counterpart(set));
            if changed || marked || baseline {
                self.explorations.dirty.insert(set.id);
            }
            set.due = (!matches!(set.scope, Scope::Diff(ReviewSpec::Commit(_))))
                .then_some(now + INTERVAL);
        }
        if let Some(other) = other {
            self.save_transfer_destination(primary, other, &outgoing);
        }
        active_changed
    }

    fn save_transfer_destination(
        &mut self,
        primary: &Review,
        destination: &Review,
        transferred: &Transfers,
    ) {
        let scope = Scope::Diff(destination.spec.clone());
        if transferred.is_empty()
            || self.explorations.sets.len() >= MAX_SETS
            || self.explorations.sets.values().any(|set| {
                set.scope == scope
                    && (set.root == destination.root
                        // An explicit New may have queued a scan since this
                        // ticket was issued, before resolving its worktree root.
                        || (!set.ready && set.root.starts_with(&destination.root)))
            })
        {
            return;
        }
        let id = self.explorations.fresh_id();
        let mut set = Coverage::new(id, destination.root.clone(), scope, Vec::new());
        destination.reconcile(&mut set);
        if apply_transfer(&mut set, transferred) {
            primary.record_as_counterpart(&mut set);
            self.explorations.insert_new(set);
        }
    }
}

fn apply_transfer(set: &mut Coverage, transferred: &Transfers) -> bool {
    let mut changed = false;
    for (path, rows) in transferred {
        if let Some(file) = set.files.get_mut(path) {
            changed |= file.mark_rows(rows.iter().copied());
        }
    }
    changed
}

fn excluded(path: &Path, excluded: &BTreeSet<PathBuf>) -> bool {
    path.ancestors().any(|ancestor| excluded.contains(ancestor))
}

fn collect_transfer(
    set: &Coverage,
    current_side: &ReviewFiles,
    destination: &ReviewFiles,
    transfers: &mut Transfers,
) {
    let Some(previous_other) = &set.counterpart else {
        return;
    };
    let empty = diff::Rows::default();
    for (path, file) in &set.files {
        if let Some(old) = file.rows().filter(|_| file.has_visits())
            && let Some(new_destination) = destination.get(path)
        {
            let rows = moved_rows(
                old,
                current_side.get(path).map_or(&empty, |file| &file.rows),
                previous_other.get(path).unwrap_or(&empty),
                &new_destination.rows,
            );
            for (from, to) in rows {
                if file.seen(from) {
                    transfers.entry(path.clone()).or_default().insert(to);
                }
            }
        }
    }
}

pub(super) fn moved_rows(
    old_source: &diff::Rows,
    source: &diff::Rows,
    old_destination: &diff::Rows,
    destination: &diff::Rows,
) -> Vec<(usize, usize)> {
    if old_source.len() <= source.len() || old_destination.len() >= destination.len() {
        return Vec::new();
    }
    let remaining = diff::remap(old_source, source);
    let already_there = diff::remap(old_destination, destination);
    // An unmatched row alone is not evidence that it left or arrived: it
    // could be ambiguous. Require complete mappings of the surviving source
    // and prior destination before interpreting any unmatched row as moved.
    if remaining.len() != source.len() || already_there.len() != old_destination.len() {
        return Vec::new();
    }
    let remaining: BTreeSet<_> = remaining.into_iter().map(|(from, _)| from).collect();
    let already_there: BTreeSet<_> = already_there.into_iter().map(|(_, to)| to).collect();
    diff::remap(old_source, destination)
        .into_iter()
        .filter(|(from, to)| !remaining.contains(from) && !already_there.contains(to))
        .collect()
}
