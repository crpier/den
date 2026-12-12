//! Window-local spelling controls; revision-bound results shared by split views.
mod dictionary;
mod hunspell;
mod prose;
#[cfg(test)]
mod tests;

use self::prose::{Prose, dictionary_word};
use super::{DocumentId, Effect, Input, Mode, PaneId, Workspace};
use crop::Rope;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_SOURCE: usize = 256 * 1024;

#[derive(Default)]
pub(super) struct Spell {
    windows: BTreeMap<PaneId, bool>,
    checks: BTreeMap<DocumentId, Checked>,
    dictionary_generation: u64,
    backend_error: Option<(&'static str, Instant)>,
    request_id: u64,
    pending: Option<u64>,
    menu: Option<Suggestions>,
    adding: bool,
}

struct Checked {
    revision: u64,
    marks: Arc<[Range<usize>]>,
}

#[derive(PartialEq, Eq)]
struct Origin {
    pane: PaneId,
    document: DocumentId,
    revision: u64,
    cursor: usize,
}

struct Location {
    origin: Origin,
    range: Range<usize>,
    word: String,
}

struct Suggestions {
    location: Location,
    words: Vec<String>,
    selected: usize,
}

pub(crate) struct SpellMenu<'a> {
    pub word: &'a str,
    pub choices: &'a [String],
    pub selected: usize,
}

pub struct SpellRequest(Job);
pub struct SpellResponse(Reply);

enum Job {
    Check {
        document: DocumentId,
        revision: u64,
        generation: u64,
        text: Rope,
        prose: Prose,
    },
    Suggest {
        id: u64,
        location: Location,
    },
    Add(String),
}

enum Reply {
    Checked {
        document: DocumentId,
        revision: u64,
        generation: u64,
        result: Result<Vec<Range<usize>>, &'static str>,
    },
    Suggested {
        id: u64,
        location: Location,
        result: Result<Vec<String>, &'static str>,
    },
    Added(Result<(), String>),
}

impl SpellRequest {
    pub fn suggestion_id(&self) -> Option<u64> {
        match self.0 {
            Job::Suggest { id, .. } => Some(id),
            _ => None,
        }
    }

    pub async fn run(self, dictionary_dir: Option<PathBuf>) -> SpellResponse {
        SpellResponse(match self.0 {
            Job::Check {
                document,
                revision,
                generation,
                text,
                prose,
            } => Reply::Checked {
                document,
                revision,
                generation,
                result: check(text, prose, dictionary_dir).await,
            },
            Job::Suggest { id, location } => {
                let word = dictionary_word(&location.word);
                Reply::Suggested {
                    id,
                    location,
                    result: hunspell::suggestions(&word).await,
                }
            }
            Job::Add(word) => Reply::Added(match dictionary_dir {
                Some(dir) => tokio::task::spawn_blocking(move || dictionary::add(&dir, word))
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|result| result.map_err(|error| error.to_string())),
                None => Err("Den’s state directory is unavailable".into()),
            }),
        })
    }
}

async fn check(
    text: Rope,
    prose: Prose,
    dictionary_dir: Option<PathBuf>,
) -> Result<Vec<Range<usize>>, &'static str> {
    let prepared = tokio::task::spawn_blocking(move || {
        let text = text.to_string();
        let words = prose::words(&text, prose)?;
        let personal = dictionary_dir
            .as_deref()
            .and_then(|dir| dictionary::load(dir).ok())
            .unwrap_or_default();
        let mut by_word = BTreeMap::<String, Vec<_>>::new();
        for range in words {
            let word = dictionary_word(&text[range.clone()]);
            if !personal.contains(&word) {
                by_word.entry(word).or_default().push(range);
            }
        }
        let mut input = String::new();
        for word in by_word.keys() {
            input.push_str(word);
            input.push('\n');
        }
        Some((input, by_word))
    })
    .await
    .map_err(|_| "Spell worker stopped")?;
    let Some((input, mut by_word)) = prepared else {
        return Ok(Vec::new());
    };
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let output = hunspell::misspellings(&input).await?;
    let mut marks = Vec::new();
    for word in output.lines() {
        let Some(ranges) = by_word.remove(word) else {
            continue;
        };
        marks.extend(ranges);
    }
    marks.sort_unstable_by_key(|mark| mark.start);
    Ok(marks)
}

impl Workspace {
    fn spell_enabled(&self, pane: PaneId, path: Option<&Path>) -> bool {
        self.spell
            .windows
            .get(&pane)
            .copied()
            .unwrap_or_else(|| Prose::for_path(path) != Prose::Plain)
    }

    pub(super) fn forget_spell_window(&mut self, window: PaneId) {
        self.spell.windows.remove(&window);
    }

    pub(super) fn inherit_spell_window(&mut self, new: PaneId) {
        if let Some(&enabled) = self.spell.windows.get(&self.active_pane()) {
            self.spell.windows.insert(new, enabled);
        }
    }

    pub(super) fn set_spell_check(&mut self, enabled: Option<bool>) {
        let pane = self.active_pane();
        let enabled = enabled.unwrap_or_else(|| !self.spell_enabled(pane, self.document.path()));
        self.spell.windows.insert(pane, enabled);
        if enabled {
            self.spell.backend_error = None;
        }
        self.message = if enabled {
            "Spell-check on in this window"
        } else {
            "Spell-check off in this window"
        }
        .into();
    }

    /// Call from the idle background scheduler, at most one check at a time.
    pub fn next_spell_check(&mut self) -> Option<SpellRequest> {
        let windows = std::mem::take(&mut self.spell.windows);
        self.spell.windows = windows
            .into_iter()
            .filter(|(id, _)| self.pane_document_id(*id).is_some())
            .collect();
        let active = self.active_pane();
        let documents: BTreeSet<_> = std::iter::once(active)
            .chain(
                self.panes
                    .areas()
                    .into_iter()
                    .filter(|(_, area)| area.width > 0 && area.height > 0)
                    .map(|(id, _)| id),
            )
            .filter_map(|pane| {
                let id = self.pane_document_id(pane)?;
                let document = self.document_by_id(id)?;
                (document.len() <= MAX_SOURCE && self.spell_enabled(pane, document.path()))
                    .then_some(id)
            })
            .collect();
        self.spell.checks.retain(|id, _| documents.contains(id));
        if self
            .spell
            .backend_error
            .is_some_and(|(_, retry)| Instant::now() < retry)
        {
            return None;
        }
        let active = self.active_document_id();
        // Prefer the focused buffer; never scan the same shared buffer twice.
        for id in
            std::iter::once(active).chain(documents.iter().copied().filter(|&id| id != active))
        {
            if !documents.contains(&id) {
                continue;
            }
            let document = self.document_by_id(id)?;
            if self
                .spell
                .checks
                .get(&id)
                .is_some_and(|check| check.revision == document.revision())
            {
                continue;
            }
            return Some(SpellRequest(Job::Check {
                document: id,
                revision: document.revision(),
                generation: self.spell.dictionary_generation,
                text: document.snapshot(),
                prose: Prose::for_path(document.path()),
            }));
        }
        None
    }

    pub(crate) fn spelling_marks(&self, pane: PaneId) -> Option<Arc<[Range<usize>]>> {
        let id = self.pane_document_id(pane)?;
        let document = self.document_by_id(id)?;
        let check = self.spell.checks.get(&id)?;
        (check.revision == document.revision() && self.spell_enabled(pane, document.path()))
            .then(|| check.marks.clone())
    }

    fn spell_origin(&self) -> Origin {
        Origin {
            pane: self.active_pane(),
            document: self.active_document_id(),
            revision: self.document.revision(),
            cursor: self.view.cursor,
        }
    }

    fn spell_location(&mut self) -> Option<Location> {
        let origin = self.spell_origin();
        if !self.spell_enabled(origin.pane, self.document.path()) {
            self.message = "Spell-check is off in this window (yos to enable)".into();
            return None;
        }
        if self.document.len() > MAX_SOURCE {
            self.message = "Buffer is too large for spell-check (256 KiB limit)".into();
            return None;
        }
        let Some(marks) = self.spelling_marks(origin.pane) else {
            self.message = self
                .spell
                .backend_error
                .map_or("Spell-check is not ready yet", |(error, _)| error)
                .into();
            return None;
        };
        let i = marks.partition_point(|range| range.end <= origin.cursor);
        let Some(range) = marks
            .get(i)
            .filter(|range| range.contains(&origin.cursor))
            .cloned()
        else {
            self.message = "No misspelling under the cursor".into();
            return None;
        };
        let word = self.document.slice(range.clone());
        Some(Location {
            origin,
            range,
            word,
        })
    }

    pub fn spell_suggestion_pending(&self, id: u64) -> bool {
        self.spell.pending == Some(id)
    }

    pub(super) fn request_spell_suggestions(&mut self) -> Option<Effect> {
        let location = self.spell_location()?;
        self.spell.request_id += 1;
        let id = self.spell.request_id;
        self.spell.pending = Some(id);
        Some(Effect::Spell(SpellRequest(Job::Suggest { id, location })))
    }

    pub(super) fn add_spelling(&mut self) -> Option<Effect> {
        if self.spell.adding {
            self.message = "Personal dictionary update in progress".into();
            return None;
        }
        let word = dictionary_word(&self.spell_location()?.word);
        self.spell.adding = true;
        Some(Effect::Spell(SpellRequest(Job::Add(word))))
    }

    fn spell_location_current(&self, location: &Location) -> bool {
        self.spell_origin() == location.origin
            && self.modal.mode() == Mode::Normal
            && !self.is_terminal_buffer(self.active_document_id())
            && !self.confirming_buffer_close()
            && self.prompt.is_none()
            && self.picker.is_none()
            && self.history_selection.is_none()
            && self.preview.is_none()
            && self.usage_report().is_none()
    }

    pub(crate) fn spell_menu(&self) -> Option<SpellMenu<'_>> {
        let menu = self
            .spell
            .menu
            .as_ref()
            .filter(|menu| self.spell_location_current(&menu.location))?;
        Some(SpellMenu {
            word: &menu.location.word,
            choices: &menu.words,
            selected: menu.selected,
        })
    }

    /// Even moving away and back cancels a pending menu.
    pub(super) fn cancel_spell_input(&mut self) {
        self.spell.pending = None;
        self.spell.menu = None;
    }

    pub(super) fn spell_input(&mut self, input: &Input) {
        self.spell.pending = None;
        let menu = self.spell.menu.as_mut().expect("current spell menu");
        match input {
            Input::Up | Input::Char('k') | Input::Control('k') => {
                menu.selected = menu.selected.saturating_sub(1)
            }
            Input::Down | Input::Char('j') | Input::Control('j') => {
                menu.selected = (menu.selected + 1).min(menu.words.len() - 1)
            }
            Input::Enter => {
                let menu = self.spell.menu.take().expect("current spell menu");
                let after = menu.location.range.start;
                let replacement = menu
                    .words
                    .into_iter()
                    .nth(menu.selected)
                    .expect("valid choice");
                self.edit(menu.location.range, replacement, after);
            }
            Input::Escape | Input::Control('c') | Input::Char('q') => self.spell.menu = None,
            _ => {}
        }
    }

    pub fn finish_spell(&mut self, response: SpellResponse) {
        match response.0 {
            Reply::Checked {
                document,
                revision,
                generation,
                result,
            } => {
                if self.spell.dictionary_generation != generation
                    || self.document_by_id(document).map(|doc| doc.revision()) != Some(revision)
                {
                    return;
                }
                match result {
                    Ok(marks) => {
                        self.spell.backend_error = None;
                        self.spell.checks.insert(
                            document,
                            Checked {
                                revision,
                                marks: marks.into(),
                            },
                        );
                    }
                    Err(error) => {
                        self.spell.backend_error =
                            Some((error, Instant::now() + Duration::from_secs(30)))
                    }
                }
            }
            Reply::Suggested {
                id,
                location,
                result,
            } => {
                if self.spell.pending != Some(id) {
                    return;
                }
                self.spell.pending = None;
                if !self.spell_location_current(&location) || !self.editor_navigation_focused() {
                    return;
                }
                match result {
                    Ok(words) if !words.is_empty() => {
                        self.spell.menu = Some(Suggestions {
                            location,
                            words,
                            selected: 0,
                        })
                    }
                    Ok(_) => self.message = "No spelling suggestions".into(),
                    Err(error) => self.message = error.into(),
                }
            }
            Reply::Added(result) => {
                self.spell.adding = false;
                match result {
                    Ok(()) => {
                        self.spell.dictionary_generation += 1;
                        self.spell.checks.clear();
                        self.spell.pending = None;
                        self.spell.menu = None;
                        self.message = "Added to personal dictionary".into();
                    }
                    Err(error) => {
                        self.message = format!("Could not add to personal dictionary: {error}")
                    }
                }
            }
        }
    }
}
