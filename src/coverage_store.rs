//! Atomic, private exploration state shared across editor runs.
use den::{
    state_file::PrivateFile,
    workspace::{CoverageChanges, CoverageState},
};
use std::{io, path::Path};

const STATE_FILE: PrivateFile = PrivateFile::new(
    "sets.json",
    "sets.lock",
    64 * 1024 * 1024,
    io::ErrorKind::Other,
    "exploration state exceeds its size limit",
);

pub fn load(dir: &Path) -> io::Result<CoverageState> {
    let Some(bytes) = STATE_FILE.read(dir)? else {
        return Ok(CoverageState::default());
    };
    let state: CoverageState = serde_json::from_slice(&bytes)?;
    if !state.valid() {
        return Err(io::Error::other("invalid or unsupported exploration state"));
    }
    Ok(state)
}

pub fn merge(dir: &Path, changes: CoverageChanges) -> io::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let file = STATE_FILE.lock(dir)?;
    let mut state = load(dir)?;
    changes.apply(&mut state);
    if !state.valid() {
        return Err(io::Error::other(
            "exploration state exceeds its entries limit",
        ));
    }
    file.replace(|output| {
        serde_json::to_writer(output, &state)?;
        Ok(())
    })
}
