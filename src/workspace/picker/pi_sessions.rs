//! Bounded, read-only discovery of Pi's native JSONL sessions.
use std::{
    collections::HashMap,
    env, fs,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use serde_json::Value;

use super::{Candidate, Picker, Target};

const MAX_ENTRIES: usize = 8192;
const MAX_SESSIONS: usize = 256;
const SAMPLE_BYTES: usize = 64 * 1024;

pub(super) const SEPARATOR: &str = "  ·  ";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Current,
    All,
}

#[derive(Clone)]
struct Attached {
    path: PathBuf,
    name: Option<String>,
}

#[derive(Clone)]
pub(super) struct Listing {
    working: PathBuf,
    attached: Option<Attached>,
    pub(super) scope: Scope,
}

impl Listing {
    pub(super) fn new(working: PathBuf, attached: Option<(&Path, Option<&str>)>) -> Self {
        Self {
            working,
            attached: attached.map(|(path, name)| Attached {
                path: path.to_owned(),
                name: name
                    .filter(|name| !name.trim().is_empty())
                    .map(str::to_owned),
            }),
            scope: Scope::Current,
        }
    }

    pub(super) fn list(&self, cancel: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
        let home = env::var_os("HOME").map(PathBuf::from);
        let agent = env::var_os("PI_CODING_AGENT_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
        let sessions = env::var_os("PI_CODING_AGENT_SESSION_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
        let root = session_root(
            &self.working,
            home.as_deref(),
            agent.as_deref(),
            sessions.as_deref(),
        )?;
        collect(self, &root, home.as_deref(), cancel)
    }
}

struct CandidateScope {
    current: PathBuf,
    scope: Scope,
    attached: Option<Attached>,
    matches: HashMap<PathBuf, bool>,
}

impl CandidateScope {
    fn new(listing: &Listing) -> Self {
        Self {
            current: checkout_or_directory(&listing.working),
            scope: listing.scope,
            attached: listing.attached.clone().map(|mut attached| {
                attached.path = canonical_or_original(&attached.path);
                attached
            }),
            matches: HashMap::new(),
        }
    }

    fn matches_current(&mut self, working: &Path) -> bool {
        if let Some(&matches) = self.matches.get(working) {
            return matches;
        }
        let matches = checkout_or_directory(working) == self.current;
        self.matches.insert(working.to_owned(), matches);
        matches
    }

    fn attached(&self, path: &Path) -> Option<&Attached> {
        self.attached.as_ref().filter(|attached| {
            attached.path == path
                || attached.path.file_name() == path.file_name()
                    && attached.path == canonical_or_original(path)
        })
    }
}

impl Picker {
    pub(super) fn pi_session_names_sampled(&self) -> bool {
        let sampled = |target: &Target| {
            matches!(
                target,
                Target::PiSession {
                    name_sampled: true,
                    ..
                }
            )
        };
        if self.is_empty() {
            self.candidates
                .iter()
                .flat_map(|rows| rows.iter())
                .any(|row| sampled(&row.target))
        } else {
            self.target(self.selection()).is_some_and(sampled)
        }
    }
}

fn canonical_or_original(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn checkout_or_directory(directory: &Path) -> PathBuf {
    let directory = canonical_or_original(directory);
    crate::project_path::checkout(&directory).unwrap_or(directory)
}

fn session_root(
    working: &Path,
    home: Option<&Path>,
    agent: Option<&Path>,
    sessions: Option<&Path>,
) -> io::Result<PathBuf> {
    if let Some(sessions) = sessions {
        return Ok(working.join(sessions));
    }
    let agent = agent
        .map(|agent| working.join(agent))
        .or_else(|| home.map(|home| home.join(".pi/agent")));
    // Pi reads project sessionDir even before resolving trust. Only interpret
    // this setting; never start Pi or load project code to display the picker.
    let project = configured_directory(&working.join(".pi/settings.json"))?;
    let global = if project.is_none() {
        agent
            .as_ref()
            .map(|agent| configured_directory(&agent.join("settings.json")))
            .transpose()?
            .flatten()
    } else {
        None
    };
    if let Some(directory) = project.or(global) {
        return Ok(working.join(directory));
    }
    agent.map(|agent| agent.join("sessions")).ok_or_else(|| {
        io::Error::other("Cannot locate Pi session storage; set PI_CODING_AGENT_SESSION_DIR")
    })
}

fn configured_directory(path: &Path) -> io::Result<Option<PathBuf>> {
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let file = crate::state_file::open_regular(fs::OpenOptions::new().read(true), &path)?;
    let mut bytes = Vec::new();
    file.take(SAMPLE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > SAMPLE_BYTES {
        return Err(io::Error::other(
            "Pi settings exceed 64 KiB; use an explicit session path",
        ));
    }
    let settings: Value = serde_json::from_slice(&bytes).map_err(|error| {
        io::Error::other(format!(
            "Cannot read Pi settings {}: {error}",
            path.display()
        ))
    })?;
    Ok(settings["sessionDir"]
        .as_str()
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from))
}

fn collect(
    listing: &Listing,
    root: &Path,
    home: Option<&Path>,
    cancel: &AtomicBool,
) -> io::Result<Arc<[Candidate]>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Arc::new([])),
        Err(error) => {
            return Err(io::Error::other(format!(
                "Cannot list Pi sessions in {}: {error}",
                root.display()
            )));
        }
    };
    let mut directories = vec![(true, entries)];
    let mut scanned = 0;
    let until = Instant::now() + Duration::from_secs(3);
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(io::Error::other("Picker canceled"))
        } else if Instant::now() >= until {
            Err(io::Error::other(
                "Pi session search timed out; use an explicit session path",
            ))
        } else {
            Ok(())
        }
    };
    let mut files = Vec::new();
    while let Some((root_level, entries)) = directories.last_mut() {
        check()?;
        let Some(entry) = entries.next() else {
            directories.pop();
            continue;
        };
        scanned += 1;
        if scanned > MAX_ENTRIES {
            return Err(io::Error::other(
                "Pi session storage exceeds 8192 entries; use an explicit session path",
            ));
        }
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        // Default storage has one directory per checkout; overrides may
        // store files directly. Do not follow links or recurse further.
        if *root_level && kind.is_dir() {
            if let Ok(child) = fs::read_dir(path) {
                directories.push((false, child));
            }
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((modified, path));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let mut candidates = Vec::new();
    let mut scope = CandidateScope::new(listing);
    let now = SystemTime::now();
    for (_, path) in files {
        check()?;
        if let Ok(Some(candidate)) = session_candidate(path, home, now, &mut scope) {
            candidates.push(candidate);
            if candidates.len() == MAX_SESSIONS {
                break;
            }
        }
    }
    Ok(candidates.into())
}

fn session_candidate(
    path: PathBuf,
    home: Option<&Path>,
    now: SystemTime,
    scope: &mut CandidateScope,
) -> io::Result<Option<Candidate>> {
    let file = crate::state_file::open_regular(fs::OpenOptions::new().read(true), &path)?;
    let length = file.metadata()?.len();
    let mut file = BufReader::new(file).take(SAMPLE_BYTES as u64);
    // Use the header's cwd, not the storage folder: direct sessionDir overrides
    // and checkout names that encode to the same folder can share storage.
    let mut header_bytes = Vec::new();
    file.read_until(b'\n', &mut header_bytes)?;
    let Some(header) = complete_lines(&header_bytes).next().and_then(parse) else {
        return Ok(None);
    };
    let Some(working) = header["cwd"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
    else {
        return Ok(None);
    };
    if header["type"] != "session" || header["id"].as_str().is_none_or(str::is_empty) {
        return Ok(None);
    }
    let outside_scope = !scope.matches_current(working);
    if outside_scope && scope.scope == Scope::Current {
        return Ok(None);
    }
    let mut start = Vec::new();
    file.read_to_end(&mut start)?;
    let mut name = None;
    let mut prompt = None;
    let mut last_message = None;
    for entry in complete_lines(&start).filter_map(parse) {
        note_message(&entry, &mut last_message);
        if let Some(title) = session_name(&entry) {
            name = Some(title);
        }
        if prompt.is_none() && entry["type"] == "message" && entry["message"]["role"] == "user" {
            let content = &entry["message"]["content"];
            prompt = content.as_str().and_then(compact).or_else(|| {
                content
                    .as_array()?
                    .iter()
                    .filter(|block| block["type"] == "text")
                    .find_map(|block| compact(block["text"].as_str()?))
            });
        }
    }
    let sampled = length > SAMPLE_BYTES as u64;
    if sampled {
        let offset = length - SAMPLE_BYTES as u64;
        let mut file = file.into_inner();
        file.seek(SeekFrom::Start(offset - 1))?;
        let mut tail = Vec::new();
        file.take(SAMPLE_BYTES as u64 + 1).read_to_end(&mut tail)?;
        // Only report a last-message time from the tail on long sessions.
        // Head timestamps could predate unsampled messages in the middle.
        last_message = None;
        // Drop the partial first record (or its separating newline).
        for entry in complete_lines(&tail).skip(1).filter_map(parse) {
            note_message(&entry, &mut last_message);
            if let Some(title) = session_name(&entry) {
                name = Some(title);
            }
        }
    }
    let attached = scope.attached(&path);
    // Pi knows the current name even when every rename record is outside our
    // samples. An authoritative unnamed session also supersedes a stale name.
    let name = attached.map_or(name, |session| session.name.clone());
    let named = name.is_some();
    let mut opening_prompt = prompt;
    let title = name.or_else(|| opening_prompt.take()).unwrap_or_else(|| {
        compact(
            path.file_stem()
                .and_then(|part| part.to_str())
                .unwrap_or_default(),
        )
        .unwrap_or_else(|| "Untitled session".into())
    });
    let cwd = crate::project_path::display(working, None, home);
    let cwd = compact(&cwd).unwrap_or_default();
    Ok(Some(Candidate {
        label: format!("{title}{SEPARATOR}{cwd}"),
        target: Target::PiSession {
            attached: attached.is_some(),
            name_sampled: sampled && attached.is_none(),
            path,
            title_bytes: title.len(),
            named,
            outside_scope,
            last_message_age: last_message.map(|timestamp| age(timestamp, now)),
            opening_prompt,
        },
    }))
}

fn note_message(entry: &Value, last: &mut Option<u64>) {
    if entry["type"] == "message"
        && matches!(
            entry["message"]["role"].as_str(),
            Some("user" | "assistant")
        )
    {
        *last = entry["message"]["timestamp"].as_u64();
    }
}

fn age(milliseconds: u64, now: SystemTime) -> String {
    let elapsed = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(Duration::from_millis(milliseconds))
        .as_secs();
    match elapsed {
        0..60 => "<1m".into(),
        60..3600 => format!("{}m", elapsed / 60),
        3600..86400 => format!("{}h", elapsed / 3600),
        _ => format!("{}d", elapsed / 86400),
    }
}

fn complete_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split_inclusive(|&byte| byte == b'\n')
        .filter(|line| line.ends_with(b"\n"))
}

fn parse(line: &[u8]) -> Option<Value> {
    serde_json::from_slice(line).ok()
}

fn session_name(entry: &Value) -> Option<String> {
    (entry["type"] == "session_info").then_some(())?;
    entry["name"].as_str().and_then(compact)
}

fn compact(text: &str) -> Option<String> {
    let mut chars = text
        .split_whitespace()
        .flat_map(|word| word.chars().chain([' ']))
        .filter(|c| !c.is_control());
    let mut label: String = chars.by_ref().take(120).collect();
    label.truncate(label.trim_end().len());
    if chars.next().is_some() {
        label.push('…');
    }
    (!label.is_empty()).then_some(label)
}

#[cfg(test)]
mod tests {
    use super::super::{Output, PickerRequest, PickerResponse, Work};
    use super::*;
    use crate::{
        editing::Input,
        workspace::{Effect, PiEvent, PiRequest, PiUpdate, Workspace},
    };
    use serde_json::json;

    fn write_session(path: &Path, working: &Path, name: &str, prompt: &str) {
        let id = path.file_stem().unwrap().to_str().unwrap();
        let header = json!({"type": "session", "id": id, "cwd": working});
        let message = json!({"type": "message", "message": {
            "role": "user", "content": prompt, "timestamp": 0
        }});
        let info = json!({"type": "session_info", "name": name});
        fs::write(path, format!("{header}\n{message}\n{info}\n")).unwrap();
    }

    fn picker_request(effect: Option<Effect>) -> PickerRequest {
        let Some(Effect::Picker(request)) = effect else {
            panic!("expected a picker worker");
        };
        request
    }

    fn finish_listing(workspace: &mut Workspace, effect: Option<Effect>, storage: &Path) {
        // Use the real listing and filter workers against only our fixture storage.
        let request = picker_request(effect);
        let Work::PiSessions(listing) = request.work else {
            panic!("expected Pi session discovery");
        };
        let result = collect(&listing, storage, None, &request.token)
            .map(Output::Candidates)
            .map_err(|error| error.to_string());
        let filter = picker_request(workspace.finish_picker(PickerResponse {
            token: request.token,
            result,
            restored: None,
        }));
        assert!(workspace.finish_picker(filter.run()).is_none());
    }

    fn open_picker(workspace: &mut Workspace) -> Option<Effect> {
        for c in ":pisessions".chars() {
            assert!(workspace.handle(Input::Char(c)).is_none());
        }
        workspace.handle(Input::Enter)
    }

    #[test]
    fn age_comes_from_the_last_conversation_message_not_a_rename_or_tool_result() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fixture.jsonl");
        fs::write(&path, concat!(
            "{\"type\":\"session\",\"id\":\"fixture\",\"cwd\":\"/project\"}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"Original prompt\",\"timestamp\":1000}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"timestamp\":120000}}\n",
            "{\"type\":\"message\",\"message\":{\"role\":\"toolResult\",\"timestamp\":580000}}\n",
            "{\"type\":\"session_info\",\"name\":\"Named session\"}\n"
        )).unwrap();
        let mut scope = CandidateScope::new(&Listing::new("/project".into(), None));
        let session = session_candidate(
            path,
            None,
            SystemTime::UNIX_EPOCH + Duration::from_secs(600),
            &mut scope,
        )
        .unwrap()
        .unwrap();
        let Target::PiSession {
            title_bytes,
            named,
            last_message_age,
            opening_prompt,
            ..
        } = session.target
        else {
            panic!("expected a session row");
        };
        assert!(named);
        assert_eq!(title_bytes, "Named session".len());
        assert_eq!(last_message_age.as_deref(), Some("8m"));
        assert_eq!(opening_prompt.as_deref(), Some("Original prompt"));
    }

    #[test]
    fn settings_resolve_session_storage_in_pi_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("checkout");
        let agent = tmp.path().join("agent");
        fs::create_dir_all(cwd.join(".pi")).unwrap();
        fs::create_dir(&agent).unwrap();
        let root = |override_dir| {
            session_root(&cwd, Some(tmp.path()), Some(&agent), override_dir).unwrap()
        };
        assert_eq!(root(None), agent.join("sessions"));
        fs::write(agent.join("settings.json"), r#"{"sessionDir":"global"}"#).unwrap();
        assert_eq!(root(None), cwd.join("global"));
        fs::write(
            cwd.join(".pi/settings.json"),
            r#"{"sessionDir":"project logs"}"#,
        )
        .unwrap();
        assert_eq!(root(None), cwd.join("project logs"));
        assert_eq!(root(Some(Path::new("env"))), cwd.join("env"));
    }

    #[test]
    fn reads_named_and_unnamed_sessions_without_following_symlinks_or_deep_directories() {
        use std::{fs::FileTimes, os::unix::fs::symlink};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let folder = root.join("--project--");
        fs::create_dir_all(folder.join("too-deep")).unwrap();
        let header =
            "{\"type\":\"session\",\"id\":\"fixture\",\"cwd\":\"/home/user/my project\"}\n";
        let prompt = "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"First\\nquestion\"}]}}\n";
        let latest = folder.join("latest.jsonl");
        let older = root.join("earlier.jsonl");
        fs::write(&older, format!("{header}{prompt}")).unwrap();
        fs::File::open(&older)
            .unwrap()
            .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
        fs::write(&latest, format!("{header}{prompt}{}\n{{\"type\":\"session_info\",\"name\":\"Renamed conversation\"}}\n", "x".repeat(SAMPLE_BYTES * 2))).unwrap();
        fs::write(root.join("malformed.jsonl"), "not Pi\n").unwrap();
        fs::write(folder.join("too-deep/ignored.jsonl"), header).unwrap();
        symlink(&latest, root.join("alias.jsonl")).unwrap();
        let listing = Listing::new("/home/user/my project".into(), None);
        let rows = collect(
            &listing,
            root,
            Some(Path::new("/home/user")),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "Renamed conversation  ·  ~/my project");
        assert!(
            matches!(&rows[0].target, Target::PiSession { path, named: true, title_bytes: 20, last_message_age: None, .. } if path == &latest)
        );
        assert_eq!(rows[1].label, "First question  ·  ~/my project");
        assert!(collect(&listing, root, None, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn current_checkout_includes_subdirectories_before_limiting_recent_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let working = tmp.path().join("project");
        let nested = working.join("src");
        let sibling = tmp.path().join("project-worktree");
        let storage = tmp.path().join("storage");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(working.join(".git")).unwrap();
        fs::create_dir(&sibling).unwrap();
        fs::write(
            sibling.join(".git"),
            "gitdir: ../project/.git/worktrees/other\n",
        )
        .unwrap();
        fs::create_dir(&storage).unwrap();
        let local = storage.join("old.jsonl");
        let alias = tmp.path().join("project-alias");
        std::os::unix::fs::symlink(&working, &alias).unwrap();
        write_session(
            &local,
            &alias.join("src"),
            "Old local conversation",
            "local",
        );
        fs::File::open(&local)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))
            .unwrap();
        for i in 0..MAX_SESSIONS {
            write_session(
                &storage.join(format!("new{i}.jsonl")),
                &sibling,
                "New",
                "elsewhere",
            );
        }
        let attached = local.canonicalize().unwrap();
        let mut listing = Listing::new(working, Some((&attached, Some("Live local name"))));
        let cancel = AtomicBool::new(false);
        let rows = collect(&listing, &storage, None, &cancel).unwrap();
        assert!(matches!(
            &*rows,
            [Candidate {
                target: Target::PiSession { path, attached: true, outside_scope: false, .. }, ..
            }] if *path == local
        ));
        assert!(rows[0].label.starts_with("Live local name"));

        listing.scope = Scope::All;
        let rows = collect(&listing, &storage, None, &cancel).unwrap();
        assert_eq!(rows.len(), MAX_SESSIONS);
        assert!(rows.iter().all(|row| matches!(
            row.target,
            Target::PiSession {
                attached: false,
                outside_scope: true,
                ..
            }
        )));
    }

    #[test]
    fn outside_git_scope_uses_the_working_directory_not_its_descendants() {
        let tmp = tempfile::tempdir().unwrap();
        let working = tmp.path().join("today");
        let nested = working.join("nested");
        fs::create_dir_all(&nested).unwrap();
        write_session(&tmp.path().join("here.jsonl"), &working, "Here", "here");
        write_session(
            &tmp.path().join("nested.jsonl"),
            &nested,
            "Nested",
            "nested",
        );
        let listing = Listing::new(working, None);
        let rows = collect(&listing, tmp.path(), None, &AtomicBool::new(false)).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].label.starts_with("Here"));
    }

    #[test]
    fn picker_filters_by_the_authoritative_attached_name_and_its_renames() {
        use std::{fs::OpenOptions, io::Write};

        let tmp = tempfile::tempdir().unwrap();
        let launch = tmp.path().join("launch");
        let checkout = tmp.path().join("checkout");
        let storage = tmp.path().join("history");
        for dir in [&launch, &checkout, &storage] {
            fs::create_dir(dir).unwrap();
        }
        let attached = storage.join("attached.jsonl");
        let detached = storage.join("detached.jsonl");
        let chosen_name = format!("{} Chosen ticket", "Long ".repeat(27));
        for (path, cwd, sampled, actual) in [
            (&attached, &checkout, "Outdated title", chosen_name.as_str()),
            (&detached, &launch, "", "Unsampled other ticket"),
        ] {
            write_session(path, cwd, sampled, "Opening prompt");
            let mut file = OpenOptions::new().append(true).open(path).unwrap();
            let padding = "x".repeat(SAMPLE_BYTES + 32);
            let name = json!({"type": "session_info", "name": actual});
            writeln!(file, "{padding}\n{name}\n{padding}").unwrap();
        }

        let mut workspace = Workspace::new(crate::document::Document::from_text(""));
        workspace.layout_panes(100, 25);
        workspace.set_project_root(Some(launch));
        for c in format!(":pi {}", attached.display()).chars() {
            assert!(workspace.handle(Input::Char(c)).is_none());
        }
        let Some(Effect::Pi(PiRequest::Open { generation, .. })) = workspace.handle(Input::Enter)
        else {
            panic!("expected to attach the explicit native session");
        };
        let report_name = |workspace: &mut Workspace, name: Option<&str>| {
            workspace.finish_pi(PiUpdate {
                generation,
                event: PiEvent::SessionInfo {
                    id: Some("attached".into()),
                    name: name.map(str::to_owned),
                    thinking: None,
                },
            });
        };
        for event in [
            PiEvent::SessionFile(attached.clone()),
            PiEvent::SessionWorkingDirectory(checkout),
            PiEvent::Ready,
        ] {
            workspace.finish_pi(PiUpdate { generation, event });
        }

        for (name, old) in [
            (chosen_name.as_str(), "Outdated title"),
            ("Renamed attachment", chosen_name.as_str()),
        ] {
            report_name(&mut workspace, Some(name));
            let effect = open_picker(&mut workspace);
            finish_listing(&mut workspace, effect, &storage);
            let picker = workspace.picker().unwrap();
            assert_eq!(picker.len(), 1);
            assert!(
                picker
                    .status()
                    .unwrap()
                    .contains(":pi /absolute/session.jsonl")
            );
            let effect = workspace.handle(Input::Control('f'));
            finish_listing(&mut workspace, effect, &storage);
            for _ in 0..2 {
                let request = picker_request(workspace.handle(Input::Control('t')));
                assert!(workspace.finish_picker(request.run()).is_none());
            }
            assert_eq!(workspace.picker().unwrap().filter_mode(), "Exact");

            let filter = picker_request(workspace.handle(Input::Paste(old.into())));
            assert!(workspace.finish_picker(filter.run()).is_none());
            assert!(workspace.picker().unwrap().is_empty());
            assert!(
                workspace
                    .picker()
                    .unwrap()
                    .status()
                    .unwrap()
                    .contains("Names sampled")
            );

            let _ = workspace.handle(Input::Control('u'));
            let filter = picker_request(workspace.handle(Input::Paste(name.into())));
            assert!(workspace.finish_picker(filter.run()).is_none());
            let picker = workspace.picker().unwrap();
            assert_eq!(picker.len(), 1);
            assert!(picker.label(0).unwrap().starts_with(name));
            assert!(matches!(
                picker.target(0),
                Some(Target::PiSession { path, attached: true, named: true, outside_scope: true, .. })
                    if path == &attached
            ));
            workspace.handle(Input::Control('c'));
            assert!(workspace.picker().is_none());
        }
    }

    #[test]
    fn changing_pi_session_scope_preserves_the_filter_and_cancels_stale_acceptance() {
        use ratatui::{Terminal, backend::TestBackend};

        let tmp = tempfile::tempdir().unwrap();
        let checkout = tmp.path().join("primary");
        let other_checkout = tmp.path().join("another-worktree");
        let storage = tmp.path().join("storage");
        fs::create_dir_all(checkout.join(".git")).unwrap();
        fs::create_dir_all(other_checkout.join(".git")).unwrap();
        fs::create_dir(&storage).unwrap();
        let other = storage.join("other.jsonl");
        let origin = checkout.join("origin.txt");
        fs::write(&origin, "original pane\n").unwrap();
        write_session(
            &storage.join("local.jsonl"),
            &checkout,
            "Local",
            "local details",
        );
        write_session(
            &other,
            &other_checkout,
            "Named elsewhere",
            "matching prompt",
        );

        let mut workspace = Workspace::open(&origin).unwrap();
        workspace.layout_panes(100, 25);
        workspace.set_project_root(Some(checkout));
        let pin = workspace.pinned_project().unwrap().to_owned();
        let initial = open_picker(&mut workspace);
        finish_listing(&mut workspace, initial, &storage);
        let picker = workspace.picker().unwrap();
        assert_eq!(picker.heading(), "Pi sessions · Current");
        assert_eq!(picker.source_controls(18), "Ctrl-f all");
        assert!(picker.label(0).unwrap().starts_with("Local"));
        assert_eq!(picker.len(), 1);

        let filter = picker_request(workspace.handle(Input::Paste("matching prompt".into())));
        let token = filter.token.clone();
        let stale = filter.run();
        assert!(workspace.handle(Input::Enter).is_none());
        assert!(workspace.picker().unwrap().acceptance.is_some());
        let broaden = workspace.handle(Input::Control('f'));
        assert!(token.load(Ordering::Relaxed));
        assert!(workspace.finish_picker(stale).is_none());
        finish_listing(&mut workspace, broaden, &storage);

        let picker = workspace.picker().unwrap();
        assert_eq!(picker.heading(), "Pi sessions · All");
        assert_eq!(picker.source_controls(18), "Ctrl-f current");
        assert_eq!(picker.query(), "matching prompt");
        assert_eq!(picker.query_cursor(), "matching prompt".len());
        assert!(picker.acceptance.is_none());
        assert_eq!(picker.len(), 1);
        assert!(picker.label(0).unwrap().starts_with("Named elsewhere"));

        let mut narrow = Terminal::new(TestBackend::new(22, 10)).unwrap();
        narrow
            .draw(|frame| crate::terminal_ui::render(frame, &mut workspace))
            .unwrap();
        assert!(narrow.backend().buffer().content().iter().any(|cell| {
            cell.symbol() == "!" && cell.fg == crate::theme::Theme::MACCHIATO.syntax.literal.into()
        }));

        assert!(workspace.handle(Input::Escape).is_none());
        let local = workspace.handle(Input::Control('f'));
        finish_listing(&mut workspace, local, &storage);
        let picker = workspace.picker().unwrap();
        assert_eq!(picker.query(), "matching prompt");
        assert_eq!(picker.query_view().mode, super::super::Mode::Normal);
        assert!(picker.is_empty());
        assert!(workspace.handle(Input::Escape).is_none());
        assert!(workspace.picker().is_none());
        assert_eq!(
            workspace.document.path(),
            Some(origin.canonicalize().unwrap().as_path())
        );

        let initial = open_picker(&mut workspace);
        finish_listing(&mut workspace, initial, &storage);
        let broaden = workspace.handle(Input::Control('f'));
        finish_listing(&mut workspace, broaden, &storage);
        let query = picker_request(workspace.handle(Input::Paste("another-worktree".into())));
        assert!(workspace.finish_picker(query.run()).is_none());
        workspace.layout_panes(100, 25);
        let Some(Effect::Pi(PiRequest::Open {
            session: Some(session),
            ..
        })) = workspace.handle(Input::Enter)
        else {
            panic!("expected to resume a saved session by path");
        };
        assert_eq!(Path::new(&session), other);
        assert_eq!(workspace.pinned_project(), Some(pin.as_path()));
    }
}
