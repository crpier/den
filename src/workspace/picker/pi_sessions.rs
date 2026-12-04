//! Bounded, read-only discovery of Pi's native JSONL sessions.
use std::{
    env, fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use serde_json::Value;

use super::{Candidate, Target};

const MAX_ENTRIES: usize = 8192;
const MAX_SESSIONS: usize = 256;
const SAMPLE_BYTES: usize = 64 * 1024;

pub(super) fn list(working: &Path, cancel: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
    let home = env::var_os("HOME").map(PathBuf::from);
    let agent = env::var_os("PI_CODING_AGENT_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let sessions = env::var_os("PI_CODING_AGENT_SESSION_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let root = session_root(
        working,
        home.as_deref(),
        agent.as_deref(),
        sessions.as_deref(),
    )?;
    collect(&root, home.as_deref(), cancel)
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

fn collect(root: &Path, home: Option<&Path>, cancel: &AtomicBool) -> io::Result<Arc<[Candidate]>> {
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
    let now = SystemTime::now();
    for (_, path) in files.into_iter().take(MAX_SESSIONS) {
        check()?;
        if let Ok(Some(candidate)) = session_candidate(path, home, now) {
            candidates.push(candidate);
        }
    }
    Ok(candidates.into())
}

fn session_candidate(
    path: PathBuf,
    home: Option<&Path>,
    now: SystemTime,
) -> io::Result<Option<Candidate>> {
    let mut file = crate::state_file::open_regular(fs::OpenOptions::new().read(true), &path)?;
    let length = file.metadata()?.len();
    let mut start = Vec::new();
    (&mut file)
        .take(SAMPLE_BYTES as u64)
        .read_to_end(&mut start)?;
    let mut entries = complete_lines(&start);
    let Some(header) = entries.next().and_then(parse) else {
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
    let mut name = None;
    let mut prompt = None;
    let mut last_message = None;
    for entry in entries.filter_map(parse) {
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
    if length > SAMPLE_BYTES as u64 {
        let offset = length - SAMPLE_BYTES as u64;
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
    let named_title_bytes = name.as_ref().map(String::len);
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
        label: format!("{title}  ·  {cwd}"),
        target: Target::PiSession {
            path,
            named_title_bytes,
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
    use super::*;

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
        let session = session_candidate(
            path,
            None,
            SystemTime::UNIX_EPOCH + Duration::from_secs(600),
        )
        .unwrap()
        .unwrap();
        let Target::PiSession {
            named_title_bytes,
            last_message_age,
            opening_prompt,
            ..
        } = session.target
        else {
            panic!("expected a session row");
        };
        assert_eq!(named_title_bytes, Some("Named session".len()));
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
        let rows = collect(root, Some(Path::new("/home/user")), &AtomicBool::new(false)).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "Renamed conversation  ·  ~/my project");
        assert!(
            matches!(&rows[0].target, Target::PiSession { path, named_title_bytes: Some(20), last_message_age: None, .. } if path == &latest)
        );
        assert_eq!(rows[1].label, "First question  ·  ~/my project");
        assert!(collect(root, None, &AtomicBool::new(true)).is_err());
    }
}
