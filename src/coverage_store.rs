//! Atomic, private exploration state shared across editor runs.
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

use den::workspace::{CoverageChanges, CoverageState};

use crate::state_file::{lock_state, open_regular};

const MAX_BYTES: usize = 64 * 1024 * 1024;
const FILE: &str = "sets.json";

pub fn load(dir: &Path) -> io::Result<CoverageState> {
    let file = match open_regular(OpenOptions::new().read(true), &dir.join(FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(CoverageState::default());
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("exploration state exceeds its size limit"));
    }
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
    let _lock = lock_state(dir, "sets.lock")?;
    let mut state = load(dir)?;
    changes.apply(&mut state);
    if !state.valid() {
        return Err(io::Error::other(
            "exploration state exceeds its entries limit",
        ));
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut output = BoundedWriter {
            inner: io::BufWriter::new(&mut file),
            remaining: MAX_BYTES,
        };
        serde_json::to_writer(&mut output, &state)?;
        output.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist(dir.join(FILE))?;
    Ok(())
}

struct BoundedWriter<W> {
    inner: W,
    remaining: usize,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(io::Error::other("exploration state exceeds its size limit"));
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
