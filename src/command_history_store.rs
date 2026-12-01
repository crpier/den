//! Private Ex command recall, persisted on orderly exit.
use crate::state_file::{lock_state, open_regular};
use den::workspace::{MAX_COMMAND_BYTES, PROMPT_HISTORY_LIMIT};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

const MAX_BYTES: usize = PROMPT_HISTORY_LIMIT * (MAX_COMMAND_BYTES + 1);

pub fn load(dir: &Path) -> io::Result<Vec<String>> {
    let file = match open_regular(OpenOptions::new().read(true), &dir.join("commands")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut text = String::new();
    file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text)?;
    if text.len() > MAX_BYTES {
        return Err(io::Error::other("command history exceeds size limit"));
    }
    let entries: Vec<_> = text.lines().take(PROMPT_HISTORY_LIMIT + 1).collect();
    if entries.len() > PROMPT_HISTORY_LIMIT
        || entries.iter().any(|entry| {
            entry.is_empty() || entry.len() > MAX_COMMAND_BYTES || entry.contains('\r')
        })
    {
        return Err(io::Error::other("invalid command history"));
    }
    Ok(entries.into_iter().map(str::to_owned).collect())
}

pub fn merge(dir: &Path, submitted: Vec<String>) -> io::Result<()> {
    if submitted.is_empty() {
        return Ok(());
    }
    let _lock = lock_state(dir, "commands.lock")?;
    let saved = load(dir)?;
    let mut seen = HashSet::new();
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    for entry in submitted
        .iter()
        .chain(&saved)
        .filter(|entry| seen.insert(entry.as_str()))
        .take(PROMPT_HISTORY_LIMIT)
    {
        writeln!(temp, "{entry}")?;
    }
    temp.as_file().sync_all()?;
    temp.persist(dir.join("commands"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn orderly_exits_merge_submissions_newest_first_and_deduplicate() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("prompt");
        assert!(load(&dir).unwrap().is_empty());
        merge(&dir, vec!["edit café.txt".into(), "wrap".into()]).unwrap();
        merge(&dir, vec!["wrap".into(), "quit".into()]).unwrap();
        assert_eq!(load(&dir).unwrap(), ["wrap", "quit", "edit café.txt"]);
        assert_eq!(
            fs::metadata(dir.join("commands"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn concurrent_exits_keep_both_submissions() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::thread::scope(|scope| {
            scope.spawn(|| merge(dir, vec!["edit first".into()]).unwrap());
            scope.spawn(|| merge(dir, vec!["edit second".into()]).unwrap());
        });
        let mut entries = load(dir).unwrap();
        entries.sort();
        assert_eq!(entries, ["edit first", "edit second"]);
    }

    #[test]
    fn merge_truncates_old_entries_and_refuses_corrupt_state() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let saved: Vec<_> = (0..PROMPT_HISTORY_LIMIT)
            .map(|index| format!("edit file{index}"))
            .collect();
        merge(dir, saved.clone()).unwrap();
        merge(dir, vec!["quit".into()]).unwrap();
        let recent = load(dir).unwrap();
        assert_eq!(recent.len(), PROMPT_HISTORY_LIMIT);
        assert_eq!(recent[0], "quit");
        assert_eq!(recent[1..], saved[..PROMPT_HISTORY_LIMIT - 1]);
        let path = dir.join("commands");
        fs::write(&path, [0xff]).unwrap();
        assert!(merge(dir, vec!["wrap".into()]).is_err());
        assert_eq!(fs::read(path).unwrap(), [0xff]);
    }
}
