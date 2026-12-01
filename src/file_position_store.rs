//! Private cursor positions shared by Den processes on orderly exit.
use crate::state_file::{lock_state, open_regular};
use den::workspace::SavedFilePosition;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

const VERSION: u32 = 1;
const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const DATA_FILE: &str = "positions.json";

#[derive(Deserialize, Serialize)]
struct State {
    version: u32,
    entries: Vec<SavedFilePosition>,
}

fn valid(entry: &SavedFilePosition) -> bool {
    let path = entry.path.as_encoded_bytes();
    Path::new(&entry.path).is_absolute() && path.len() <= MAX_PATH_BYTES && !path.contains(&0)
}

pub fn load(dir: &Path) -> io::Result<Vec<SavedFilePosition>> {
    let file = match open_regular(OpenOptions::new().read(true), &dir.join(DATA_FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file positions exceed their size limit",
        ));
    }
    let state: State = serde_json::from_slice(&bytes)?;
    if state.version != VERSION
        || state.entries.len() > MAX_ENTRIES
        || !state.entries.iter().all(valid)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or unsupported file positions",
        ));
    }
    Ok(state.entries)
}

pub fn merge(dir: &Path, new: Vec<SavedFilePosition>) -> io::Result<()> {
    if new.is_empty() {
        return Ok(());
    }
    let _lock = lock_state(dir, "positions.lock")?;
    let mut positions = BTreeMap::new();
    for entry in load(dir)?.into_iter().chain(new.into_iter().filter(valid)) {
        let current = positions
            .entry(entry.path.clone())
            .or_insert_with(|| entry.clone());
        if current.timestamp <= entry.timestamp {
            *current = entry;
        }
    }
    let mut entries: Vec<_> = positions.into_values().collect();
    entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.timestamp));
    // Unix OsString serializes as a byte array. Reserve enough room even at four JSON bytes per byte.
    let mut remaining = MAX_BYTES - 128;
    let keep = entries
        .iter()
        .take(MAX_ENTRIES)
        .take_while(|entry| {
            let estimate = entry.path.as_encoded_bytes().len() * 4 + 160;
            if estimate > remaining {
                return false;
            }
            remaining -= estimate;
            true
        })
        .count();
    entries.truncate(keep);
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut output = io::BufWriter::new(&mut temp);
        serde_json::to_writer(
            &mut output,
            &State {
                version: VERSION,
                entries,
            },
        )?;
        output.flush()?;
    }
    temp.as_file().sync_all()?;
    temp.persist(dir.join(DATA_FILE))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, sync::Barrier, thread};

    #[test]
    fn concurrent_updates_preserve_distinct_paths_and_keep_the_newer_visit() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let barrier = Barrier::new(2);
        let newer = SavedFilePosition {
            path: OsString::from_vec(b"/a/\xff".to_vec()),
            line: 8,
            column: 2,
            timestamp: 20,
        };
        let older = SavedFilePosition {
            line: 1,
            timestamp: 10,
            ..newer.clone()
        };
        let other = SavedFilePosition {
            path: "/other".into(),
            ..older
        };
        thread::scope(|scope| {
            for updates in [vec![newer.clone()], vec![older, other.clone()]] {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    merge(dir, updates).unwrap();
                });
            }
        });
        assert_eq!(load(dir).unwrap(), [newer, other]);
    }
}
