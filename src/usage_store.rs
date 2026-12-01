//! Versioned, private command counts. Merge only this instance's increments.
use crate::state_file::{lock_state, open_regular};
use den::workspace::UsageCounts;
use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

const MAX_BYTES: usize = 256 * 1024;

#[derive(Serialize, Deserialize)]
struct State {
    version: u32,
    counts: UsageCounts,
}

pub fn load(dir: &Path) -> io::Result<UsageCounts> {
    let file = match open_regular(OpenOptions::new().read(true), &dir.join("counts.json")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(UsageCounts::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("command usage state exceeds size limit"));
    }
    let state: State = serde_json::from_slice(&bytes)?;
    if state.version != 1
        || state.counts.keys().any(|id| {
            id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|byte| byte == b' ' || byte.is_ascii_graphic())
        })
    {
        return Err(io::Error::other(
            "invalid or unsupported command usage state",
        ));
    }
    Ok(state.counts)
}

pub fn merge(dir: &Path, delta: UsageCounts) -> io::Result<()> {
    if delta.is_empty() {
        return Ok(());
    }
    let _lock = lock_state(dir, "counts.lock")?;
    let mut counts = load(dir)?;
    for (id, amount) in delta {
        let count = counts.entry(id).or_default();
        *count = count.saturating_add(amount);
    }
    let bytes = serde_json::to_vec(&State { version: 1, counts })?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("command usage state exceeds size limit"));
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join("counts.json"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_instances_add_their_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::thread::scope(|scope| {
            scope.spawn(|| merge(dir, UsageCounts::from([("Normal j".into(), 3)])).unwrap());
            scope.spawn(|| {
                merge(
                    dir,
                    UsageCounts::from([("Normal j".into(), 4), (":q".into(), 1)]),
                )
                .unwrap()
            });
        });
        assert_eq!(
            load(dir).unwrap(),
            UsageCounts::from([("Normal j".into(), 7), (":q".into(), 1)])
        );
    }
}
