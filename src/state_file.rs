//! Private state shared by Den processes, not user document saves.
use rustix::fs::{FlockOperation, OFlags, flock};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// The filesystem policy for a private state store. The store owns its format
/// and decides whether and how to merge existing state under the lock.
pub struct PrivateFile {
    name: &'static str,
    lock_name: &'static str,
    max_bytes: usize,
    size_error_kind: io::ErrorKind,
    size_error_message: &'static str,
}

impl PrivateFile {
    pub const fn new(
        name: &'static str,
        lock_name: &'static str,
        max_bytes: usize,
        size_error_kind: io::ErrorKind,
        size_error_message: &'static str,
    ) -> Self {
        Self {
            name,
            lock_name,
            max_bytes,
            size_error_kind,
            size_error_message,
        }
    }

    pub fn read(&self, dir: &Path) -> io::Result<Option<Vec<u8>>> {
        let mut bytes = Vec::new();
        let found = self.read_into(dir, |input| input.read_to_end(&mut bytes))?;
        Ok(found.then_some(bytes))
    }

    pub fn read_text(&self, dir: &Path) -> io::Result<Option<String>> {
        let mut text = String::new();
        let found = self.read_into(dir, |input| input.read_to_string(&mut text))?;
        Ok(found.then_some(text))
    }

    fn read_into(
        &self,
        dir: &Path,
        read: impl FnOnce(&mut dyn Read) -> io::Result<usize>,
    ) -> io::Result<bool> {
        let file = match open_regular(OpenOptions::new().read(true), &dir.join(self.name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        // Bound the bytes actually read, even if the file grows after opening.
        let cap = (self.max_bytes as u64).saturating_add(1);
        if read(&mut file.take(cap))? > self.max_bytes {
            return Err(self.size_error());
        }
        Ok(true)
    }

    pub fn lock<'a>(&'a self, dir: &'a Path) -> io::Result<LockedFile<'a>> {
        Ok(LockedFile {
            state: self,
            dir,
            _lock: lock_state(dir, self.lock_name)?,
        })
    }

    fn size_error(&self) -> io::Error {
        io::Error::new(self.size_error_kind, self.size_error_message)
    }
}

/// Keep the same lock from before reading the old state through publication.
pub struct LockedFile<'a> {
    state: &'a PrivateFile,
    dir: &'a Path,
    _lock: File,
}

impl LockedFile<'_> {
    /// A failed write leaves the old state intact and drops the temporary file.
    pub fn replace(&self, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
        let path = self.dir.join(self.state.name);
        let mut temp = tempfile::NamedTempFile::new_in(self.dir)?;
        {
            let mut output = BoundedWriter {
                inner: io::BufWriter::new(temp.as_file_mut()),
                state: self.state,
                remaining: self.state.max_bytes,
            };
            write(&mut output)?;
            output.flush()?;
        }
        temp.as_file().sync_all()?;
        // Refuse a nonregular destination observed just before the rename.
        // Persist renames the entry; it does not follow a symlink.
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() => return Err(nonregular_error()),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        temp.persist(path)?;
        Ok(())
    }
}

struct BoundedWriter<'a, W> {
    inner: W,
    state: &'a PrivateFile,
    remaining: usize,
}

impl<W: Write> Write for BoundedWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.remaining {
            return Err(self.state.size_error());
        }
        let written = self.inner.write(bytes)?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn nonregular_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "expected a regular state file")
}

pub(crate) fn open_regular(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    let file = options
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(nonregular_error());
    }
    Ok(file)
}

pub(crate) fn lock_state(dir: &Path, lock_name: &str) -> io::Result<File> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Keep the lock inode stable; replacing the data file does not release it.
    let lock = open_regular(
        OpenOptions::new().write(true).create(true).mode(0o600),
        &dir.join(lock_name),
    )?;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(lock),
            Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR)
                if Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::{sys::stat::Mode, unistd::mkfifo};
    use std::os::unix::fs::{MetadataExt, symlink};

    const TEST_STATE: PrivateFile = PrivateFile::new(
        "state",
        "state.lock",
        8,
        io::ErrorKind::InvalidData,
        "test state exceeds size limit",
    );

    #[test]
    fn bounded_reads_distinguish_missing_empty_and_oversized_state() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("state");
        assert_eq!(TEST_STATE.read(dir).unwrap(), None);
        assert_eq!(TEST_STATE.read_text(dir).unwrap(), None);

        fs::write(&path, "").unwrap();
        assert_eq!(TEST_STATE.read(dir).unwrap(), Some(vec![]));
        fs::write(&path, "12345678").unwrap();
        assert_eq!(
            TEST_STATE.read_text(dir).unwrap().as_deref(),
            Some("12345678")
        );
        fs::write(&path, "123456789").unwrap();
        for error in [
            TEST_STATE.read(dir).unwrap_err(),
            TEST_STATE.read_text(dir).unwrap_err(),
        ] {
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "test state exceeds size limit");
        }
    }

    #[test]
    fn failed_replacement_preserves_old_state_and_cleans_up() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let file = TEST_STATE.lock(dir).unwrap();
        file.replace(|output| output.write_all(b"old")).unwrap();

        let error = file
            .replace(|output| {
                output.write_all(b"partial")?;
                output.flush()?;
                assert_eq!(TEST_STATE.read(dir)?.as_deref(), Some(b"old".as_slice()));
                Err(io::Error::other("serializer failed"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "serializer failed");
        assert_eq!(TEST_STATE.read(dir).unwrap().unwrap(), b"old");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);

        let error = file
            .replace(|output| {
                serde_json::to_writer(output, "too long")?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "test state exceeds size limit");
        assert_eq!(TEST_STATE.read(dir).unwrap().unwrap(), b"old");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);

        file.replace(|output| output.write_all(b"new")).unwrap();
        assert_eq!(TEST_STATE.read(dir).unwrap().unwrap(), b"new");
    }

    #[test]
    fn replacement_keeps_private_permissions_and_the_lock_inode() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private");
        TEST_STATE
            .lock(&dir)
            .unwrap()
            .replace(|output| output.write_all(b"first"))
            .unwrap();
        let lock_path = dir.join("state.lock");
        let lock_before = fs::metadata(&lock_path).unwrap();
        TEST_STATE
            .lock(&dir)
            .unwrap()
            .replace(|output| output.write_all(b"second"))
            .unwrap();
        let lock_after = fs::metadata(lock_path).unwrap();
        assert_eq!(lock_before.ino(), lock_after.ino());
        assert_eq!(lock_after.mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(dir.join("state")).unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn state_and_lock_refuse_symlinks_and_special_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("state");
        let outside = dir.join("untouched");
        let lock_path = dir.join("state.lock");
        fs::write(&outside, "original").unwrap();
        symlink(&outside, &lock_path).unwrap();
        assert!(TEST_STATE.lock(dir).is_err());
        fs::remove_file(&lock_path).unwrap();
        mkfifo(&lock_path, Mode::S_IRWXU).unwrap();
        assert!(TEST_STATE.lock(dir).is_err());
        fs::remove_file(&lock_path).unwrap();

        let file = TEST_STATE.lock(dir).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(TEST_STATE.read(dir).is_err());
        assert!(file.replace(|output| output.write_all(b"new")).is_err());
        assert_eq!(fs::read_link(&path).unwrap(), outside);
        assert_eq!(fs::read(&outside).unwrap(), b"original");
        fs::remove_file(&path).unwrap();
        mkfifo(&path, Mode::S_IRWXU).unwrap();
        assert!(TEST_STATE.read(dir).is_err());
        assert!(file.replace(|output| output.write_all(b"new")).is_err());
    }
}
