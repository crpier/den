//! Versioned, private command counts. Merge only this instance's increments.
use den::{state_file::PrivateFile, workspace::UsageCounts};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

const STATE_FILE: PrivateFile = PrivateFile::new(
    "counts.json",
    "counts.lock",
    256 * 1024,
    io::ErrorKind::Other,
    "command usage state exceeds size limit",
);

#[derive(Serialize, Deserialize)]
struct State {
    version: u32,
    counts: UsageCounts,
}

pub fn load(dir: &Path) -> io::Result<UsageCounts> {
    let Some(bytes) = STATE_FILE.read(dir)? else {
        return Ok(UsageCounts::new());
    };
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
    let file = STATE_FILE.lock(dir)?;
    let mut counts = load(dir)?;
    for (id, amount) in delta {
        let count = counts.entry(id).or_default();
        *count = count.saturating_add(amount);
    }
    file.replace(|output| {
        serde_json::to_writer(output, &State { version: 1, counts })?;
        Ok(())
    })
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
