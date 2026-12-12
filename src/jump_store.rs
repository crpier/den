//! Private, shared, versioned jump state. Only the disk merge is shared across processes.
use den::{
    state_file::PrivateFile,
    workspace::{MAX_SHARED_JUMPS, SavedJump},
};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

const VERSION: u32 = 1;
const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const STATE_FILE: PrivateFile = PrivateFile::new(
    "history.json",
    "history.lock",
    MAX_BYTES,
    io::ErrorKind::InvalidData,
    "jump state exceeds its size limit",
);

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
    let Some(bytes) = STATE_FILE.read(dir)? else {
        return Ok(Vec::new());
    };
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
    let file = STATE_FILE.lock(dir)?;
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
    file.replace(|output| {
        serde_json::to_writer(
            output,
            &State {
                version: VERSION,
                entries,
            },
        )?;
        Ok(())
    })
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
