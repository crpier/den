use crate::state_file::{lock_state, open_regular};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

use super::prose::valid_word;

const MAX_BYTES: usize = 128 * 1024;
const FILE: &str = "words.txt";

pub(super) fn load(dir: &Path) -> io::Result<BTreeSet<String>> {
    let file = match open_regular(OpenOptions::new().read(true), &dir.join(FILE)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let mut text = String::new();
    file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text)?;
    if text.len() > MAX_BYTES || text.lines().any(|word| !valid_word(word)) {
        return Err(io::Error::other("invalid or oversized personal dictionary"));
    }
    Ok(text.lines().map(str::to_owned).collect())
}

pub(super) fn add(dir: &Path, word: String) -> io::Result<()> {
    if !valid_word(&word) {
        return Err(io::Error::other("invalid dictionary word"));
    }
    let _lock = lock_state(dir, "words.lock")?;
    let mut words = load(dir)?;
    if !words.insert(word) {
        return Ok(());
    }
    if words.iter().map(|word| word.len() + 1).sum::<usize>() > MAX_BYTES {
        return Err(io::Error::other("personal dictionary is full"));
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    for word in words {
        writeln!(temp, "{word}")?;
    }
    temp.as_file().sync_all()?;
    temp.persist(dir.join(FILE))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_sessions_merge_additions_and_do_not_overwrite_invalid_state() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::thread::scope(|scope| {
            scope.spawn(|| add(dir, "Foobar".into()).unwrap());
            scope.spawn(|| add(dir, "Skribble".into()).unwrap());
        });
        add(dir, "Foobar".into()).unwrap();
        assert_eq!(
            load(dir).unwrap(),
            ["Foobar".into(), "Skribble".into()].into()
        );
        std::fs::write(dir.join(FILE), "two words\n").unwrap();
        assert!(add(dir, "another".into()).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join(FILE)).unwrap(),
            "two words\n"
        );
    }
}
