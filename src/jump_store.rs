//! Private, shared, versioned jump state. Only the disk merge is shared across processes.
use crate::state_file::{lock_state, open_regular};
use den::workspace::{MAX_SHARED_JUMPS, SavedJump};
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

const VERSION: u32 = 1;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;

#[derive(Deserialize, Serialize)]
struct State {
    version: u32,
    entries: Vec<SavedJump>,
}

fn valid(entry: &SavedJump) -> bool {
    let path = entry.path.as_encoded_bytes();
    Path::new(&entry.path).is_absolute() && path.len() <= MAX_PATH_BYTES && !path.contains(&0)
}

pub fn load(dir: &Path) -> io::Result<Vec<SavedJump>> {
    let file = match open_regular(OpenOptions::new().read(true), &dir.join("history.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "jump state exceeds its size limit",
        ));
    }
    let mut state: State = serde_json::from_slice(&bytes)?;
    if state.version != VERSION
        || state.entries.len() > MAX_SHARED_JUMPS
        || !state.entries.iter().all(valid)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or unsupported jump state",
        ));
    }
    state.entries.sort_unstable();
    state.entries.dedup();
    Ok(state.entries)
}

pub fn merge(dir: &Path, new: Vec<SavedJump>) -> io::Result<()> {
    if new.is_empty() {
        return Ok(());
    }
    let _lock = lock_state(dir, "history.lock")?;
    let mut entries = load(dir)?;
    entries.extend(new.into_iter().filter(valid));
    entries.sort_unstable();
    entries.dedup();
    entries.drain(..entries.len().saturating_sub(MAX_SHARED_JUMPS));
    // Each Unix OsString is encoded as a byte array, at most four JSON bytes per byte.
    // Leave space for the record fields and drop oldest entries before serialization.
    let mut remaining = MAX_BYTES - 128;
    let keep = entries
        .iter()
        .rev()
        .take_while(|entry| {
            let estimate = entry.path.as_encoded_bytes().len() * 4 + 160;
            if estimate > remaining {
                return false;
            }
            remaining -= estimate;
            true
        })
        .count();
    entries.drain(..entries.len() - keep);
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
    temp.persist(dir.join("history.json"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::ffi::OsStringExt, sync::Barrier, thread};

    #[test]
    fn concurrent_writers_merge_and_non_utf8_paths_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = Barrier::new(2);
        let a = SavedJump {
            timestamp: 10,
            path: std::ffi::OsString::from_vec(b"/a/\xff".to_vec()),
            line: 4,
            column: 2,
        };
        let b = SavedJump {
            timestamp: 20,
            path: "/b/path".into(),
            line: 9,
            column: 0,
        };
        thread::scope(|scope| {
            for entry in [&a, &b] {
                let dir = dir.path();
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    merge(dir, vec![entry.clone(), entry.clone()]).unwrap();
                });
            }
        });
        assert_eq!(load(dir.path()).unwrap(), [a, b]);
    }
}
