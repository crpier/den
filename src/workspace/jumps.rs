//! Given resolved locations, keep independent pane trails and a bounded record of new jumps.
use super::{DocumentId, PaneId};
use crate::editing::{Command, Motion, PageSize};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAX_SHARED_JUMPS: usize = 10_000;
const MAX_PANE_JUMPS: usize = 100;
const MAX_RUNS: usize = 10_000;
const RUN_PAUSE: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct SavedJump {
    pub timestamp: u64,
    pub path: OsString,
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Location {
    Loaded {
        document: DocumentId,
        offset: usize,
    },
    Saved {
        path: PathBuf,
        line: usize,
        column: usize,
    },
}

#[derive(Clone)]
struct Jump {
    timestamp: u64,
    location: Location,
}

impl Jump {
    fn new(location: Location) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Self {
            timestamp,
            location,
        }
    }
}

#[derive(Clone, Default)]
struct Trail {
    entries: VecDeque<Jump>,
    at: Option<usize>,
}

impl Trail {
    fn push(&mut self, jump: Jump) -> bool {
        self.at = None;
        if self
            .entries
            .back()
            .is_some_and(|previous| previous.location == jump.location)
        {
            return false;
        }
        while self.entries.len() >= MAX_PANE_JUMPS {
            self.entries.pop_front();
        }
        self.entries.push_back(jump);
        true
    }
}

pub(super) struct Travel {
    pub target: Location,
    index: usize,
    tip: Option<Jump>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Movement {
    Motion(Motion),
    Page { down: bool, size: PageSize },
}

pub(super) enum Navigation {
    Deliberate,
    Routine(Movement, usize),
}

impl Navigation {
    pub fn classify(command: &Command) -> Option<Self> {
        let (command, count) = match command {
            Command::Counted { count, command } => (&**command, *count),
            other => (other, 1),
        };
        match *command {
            Command::Move(
                Motion::FirstLine
                | Motion::LastLine
                | Motion::Line(_)
                | Motion::MatchBracket
                | Motion::FunctionBoundary { .. }
                | Motion::ScreenLine(_)
                | Motion::PercentLine(_),
            )
            | Command::DiagnosticJump { .. }
            | Command::GitJump { .. }
            | Command::ScrollTo { line: Some(_), .. } => Some(Self::Deliberate),
            Command::Move(motion) => Some(Self::Routine(Movement::Motion(motion), count)),
            Command::ScrollPage { down, size, count } => Some(Self::Routine(
                Movement::Page { down, size },
                count.unwrap_or(1),
            )),
            _ => None,
        }
    }
}

struct Run {
    movement: Movement,
    count: usize,
    start: usize,
    end: usize,
}

#[derive(Default)]
struct Nearby {
    document: DocumentId,
    runs: VecDeque<Run>,
    last: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Jumps {
    trails: BTreeMap<PaneId, Trail>,
    definitions: BTreeMap<PaneId, VecDeque<Location>>,
    nearby: BTreeMap<PaneId, Nearby>,
    new: VecDeque<Jump>,
}

impl Jumps {
    pub fn seed(&mut self, pane: PaneId, entries: Vec<SavedJump>) {
        let mut trail = Trail::default();
        for SavedJump {
            timestamp,
            path,
            line,
            column,
        } in entries.into_iter().rev().take(MAX_PANE_JUMPS).rev()
        {
            trail.push(Jump {
                timestamp,
                location: Location::Saved {
                    path: path.into(),
                    line,
                    column,
                },
            });
        }
        self.trails.insert(pane, trail);
    }

    pub fn split(&mut self, source: PaneId, new: PaneId) {
        if let Some(trail) = self.trails.get(&source) {
            self.trails.insert(new, trail.clone());
        }
        if let Some(stack) = self.definitions.get(&source) {
            self.definitions.insert(new, stack.clone());
        }
    }

    pub fn remove(&mut self, pane: PaneId) {
        self.trails.remove(&pane);
        self.nearby.remove(&pane);
        self.definitions.remove(&pane);
    }

    pub fn push_definition(&mut self, pane: PaneId, origin: Location) {
        let stack = self.definitions.entry(pane).or_default();
        if stack.len() == MAX_PANE_JUMPS {
            stack.pop_front();
        }
        stack.push_back(origin);
    }

    pub fn pop_definition(&mut self, pane: PaneId) -> Option<Location> {
        self.definitions.get_mut(&pane)?.pop_back()
    }

    pub fn record(&mut self, pane: PaneId, origin: Location) {
        self.nearby.remove(&pane);
        let jump = Jump::new(origin);
        if self.trails.entry(pane).or_default().push(jump.clone()) {
            if self.new.len() == MAX_SHARED_JUMPS {
                self.new.pop_front();
            }
            self.new.push_back(jump);
        }
    }

    pub fn plan(
        &self,
        pane: PaneId,
        current: Option<&Location>,
        backward: bool,
        count: usize,
    ) -> Option<Travel> {
        let trail = self.trails.get(&pane)?;
        let len = trail.entries.len();
        let (from, tip) = match trail.at {
            Some(index) => (index, None),
            None if backward => {
                let last = trail.entries.back()?;
                if current == Some(&last.location) {
                    (len - 1, None)
                } else {
                    (len, current.cloned().map(Jump::new))
                }
            }
            None => return None,
        };
        let index = if backward {
            from.saturating_sub(count)
        } else {
            from.saturating_add(count).min(len - 1)
        };
        (from != index).then(|| Travel {
            target: trail.entries[index].location.clone(),
            index,
            tip,
        })
    }

    pub fn finish(&mut self, pane: PaneId, travel: Travel) {
        let trail = self.trails.entry(pane).or_default();
        if let Some(tip) = travel.tip {
            // Allow one extra return point without dropping the oldest jump.
            trail.entries.push_back(tip);
        }
        trail.at = Some(travel.index);
        self.nearby.remove(&pane);
    }

    pub fn forget(&mut self, pane: PaneId, travel: &Travel) {
        if let Some(trail) = self.trails.get_mut(&pane) {
            trail.entries.remove(travel.index);
            if let Some(at) = trail.at {
                trail.at = if at == travel.index {
                    None
                } else {
                    Some(at - usize::from(at > travel.index))
                };
            }
        }
    }

    pub fn end_run(&mut self, pane: PaneId) {
        if let Some(nearby) = self.nearby.get_mut(&pane) {
            nearby.last = None;
        }
    }

    pub fn movement(
        &mut self,
        pane: PaneId,
        document: DocumentId,
        movement: Movement,
        count: usize,
        start: usize,
        end: usize,
    ) {
        let nearby = self.nearby.entry(pane).or_default();
        if nearby.document != document {
            *nearby = Nearby {
                document,
                ..Nearby::default()
            };
        }
        let now = Instant::now();
        if nearby
            .last
            .is_some_and(|last| now.duration_since(last) <= RUN_PAUSE)
            && let Some(run) = nearby.runs.back_mut()
            && run.movement == movement
            && run.end == start
        {
            run.count = run.count.saturating_add(count);
            run.end = end;
        } else {
            if nearby.runs.len() == MAX_RUNS {
                nearby.runs.pop_front();
            }
            nearby.runs.push_back(Run {
                movement,
                count,
                start,
                end,
            });
        }
        nearby.last = Some(now);
    }

    pub fn nearby_back(
        &mut self,
        pane: PaneId,
        document: DocumentId,
        current: usize,
    ) -> Option<usize> {
        let nearby = self
            .nearby
            .get_mut(&pane)
            .filter(|nearby| nearby.document == document)?;
        nearby.last = None;
        while let Some(run) = nearby.runs.pop_back() {
            if run.start != current {
                return Some(run.start);
            }
        }
        None
    }

    fn locations_mut(&mut self) -> impl Iterator<Item = &mut Location> {
        self.trails
            .values_mut()
            .flat_map(|trail| &mut trail.entries)
            .chain(&mut self.new)
            .map(|jump| &mut jump.location)
            .chain(self.definitions.values_mut().flatten())
    }

    pub fn unload(&mut self, id: DocumentId, document: &crate::document::Document) {
        let matches = |location: &Location| matches!(location, Location::Loaded { document, .. } if *document == id);
        self.nearby.retain(|_, nearby| nearby.document != id);
        for stack in self.definitions.values_mut() {
            stack.retain(|location| !matches(location));
        }
        if let Some(path) = document
            .path()
            .filter(|_| !document.is_dirty() && document.has_saved_content())
        {
            for location in self.locations_mut().filter(|location| matches(location)) {
                let Location::Loaded { offset, .. } = *location else {
                    unreachable!()
                };
                let line = document.line_of(offset);
                *location = Location::Saved {
                    path: path.to_path_buf(),
                    line,
                    column: offset - document.line_start(line),
                };
            }
        } else {
            self.new.retain(|jump| !matches(&jump.location));
            for trail in self.trails.values_mut() {
                let old_len = trail.entries.len();
                trail.entries.retain(|jump| !matches(&jump.location));
                if trail.entries.len() != old_len {
                    trail.at = None;
                }
            }
        }
    }

    pub fn bind(
        &mut self,
        document: DocumentId,
        path: &std::path::Path,
        offset: impl Fn(usize, usize) -> usize,
    ) {
        for location in self.locations_mut() {
            if let Location::Saved {
                path: saved,
                line,
                column,
            } = location
                && saved == path
            {
                *location = Location::Loaded {
                    document,
                    offset: offset(*line, *column),
                };
            }
        }
    }

    pub fn translate(&mut self, document: DocumentId, translate: impl Fn(usize) -> usize) {
        for location in self.locations_mut() {
            if let Location::Loaded {
                document: id,
                offset,
            } = location
                && *id == document
            {
                *offset = translate(*offset);
            }
        }
        for nearby in self
            .nearby
            .values_mut()
            .filter(|nearby| nearby.document == document)
        {
            nearby.last = None;
            for run in &mut nearby.runs {
                run.start = translate(run.start);
                run.end = translate(run.end);
            }
        }
    }

    pub fn outgoing(
        &self,
        current: Location,
        resolve: impl Fn(DocumentId, usize) -> Option<(OsString, usize, usize)>,
    ) -> Vec<SavedJump> {
        let tip = (!self.new.is_empty()).then(|| Jump::new(current));
        self.new
            .iter()
            .chain(&tip)
            .filter_map(|jump| {
                let (path, line, column) = match &jump.location {
                    Location::Loaded { document, offset } => resolve(*document, *offset)?,
                    Location::Saved { path, line, column } => {
                        (path.as_os_str().to_owned(), *line, *column)
                    }
                };
                Some(SavedJump {
                    timestamp: jump.timestamp,
                    path,
                    line,
                    column,
                })
            })
            .collect()
    }
}
