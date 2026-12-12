//! Bounded source snapshots for file-set and project explorations.
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use crop::Rope;
use rustix::{
    fd::OwnedFd,
    fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat},
    io::Errno,
};
use sha2::{Digest, Sha256};

use super::ScannedFile;
use crate::workspace::subprocess;

const MAX_LIST_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 65_536;
const MAX_DEPTH: usize = 64;
const MAX_FILES: usize = 8192;
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILE_LINES: usize = 256 * 1024;
const MAX_SCAN_BYTES: usize = 256 * 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(5);
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub(super) fn digest(text: &Rope) -> [u8; 32] {
    let mut hash = Sha256::new();
    for chunk in text.chunks() {
        hash.update(chunk.as_bytes());
    }
    hash.finalize().into()
}

/// Paths use the workspace's resolved absolute file identities. A scan never
/// resolves a symlink discovered beneath those identities.
pub(super) async fn scan(
    root: PathBuf,
    paths: Option<Vec<PathBuf>>,
    buffers: BTreeMap<PathBuf, Rope>,
    excluded: BTreeSet<PathBuf>,
) -> Result<BTreeMap<PathBuf, ScannedFile>, String> {
    let candidates = if let Some(paths) = paths {
        Candidates::Explicit(paths)
    } else {
        let worker_root = root.clone();
        let dir = tokio::task::spawn_blocking(move || absolute_directory(&worker_root))
            .await
            .map_err(|error| format!("Exploration worker: {error}"))?
            .map_err(|error| format!("Cannot scan {}: {error}", root.display()))?;
        match git_listing(&root).await? {
            Some(list) => Candidates::Git(dir, list),
            None => Candidates::Walk(dir),
        }
    };
    tokio::task::spawn_blocking(move || Scanner::new(buffers, excluded).scan(&root, candidates))
        .await
        .map_err(|error| format!("Exploration worker: {error}"))?
}

async fn git_listing(root: &Path) -> Result<Option<Vec<u8>>, String> {
    let args = [
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--deduplicate",
        "--",
    ];
    let output = tokio::time::timeout(
        TIME_LIMIT,
        subprocess::run_with_env("git", &args, root, None, MAX_LIST_BYTES, &[("LC_ALL", "C")]),
    )
    .await
    .map_err(|_| "Git exploration listing exceeded its time limit".to_owned())??;
    if output.status.success() {
        Ok(Some(output.stdout))
    } else {
        let error = String::from_utf8_lossy(&output.stderr);
        if error.starts_with("fatal: not a git repository") {
            Ok(None)
        } else {
            Err(format!(
                "Git could not list exploration files: {}",
                error.trim()
            ))
        }
    }
}

enum Candidates {
    Explicit(Vec<PathBuf>),
    Git(OwnedFd, Vec<u8>),
    Walk(OwnedFd),
}

struct Scanner {
    buffers: BTreeMap<PathBuf, Rope>,
    excluded: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, ScannedFile>,
    scratch: Vec<u8>,
    entries: usize,
    bytes: usize,
    deadline: Instant,
}

impl Scanner {
    fn new(buffers: BTreeMap<PathBuf, Rope>, excluded: BTreeSet<PathBuf>) -> Self {
        Self {
            buffers,
            excluded,
            files: BTreeMap::new(),
            scratch: Vec::new(),
            entries: 0,
            bytes: 0,
            deadline: Instant::now() + TIME_LIMIT,
        }
    }

    fn scan(
        mut self,
        root: &Path,
        candidates: Candidates,
    ) -> Result<BTreeMap<PathBuf, ScannedFile>, String> {
        match candidates {
            Candidates::Explicit(paths) => {
                for path in paths {
                    self.check_entry()?;
                    if self.ignored(&path) {
                        continue;
                    }
                    if let Some((parent, name)) = path.parent().zip(path.file_name())
                        && let Ok(dir) = absolute_directory(parent)
                    {
                        self.file(&dir, name, path.clone())?;
                    }
                }
            }
            Candidates::Git(dir, list) => self.git_files(root, &dir, &list)?,
            Candidates::Walk(dir) => self.walk(root, &dir, 0)?,
        }
        self.check_time()?;
        Ok(self.files)
    }

    fn git_files(&mut self, root: &Path, dir: &OwnedFd, list: &[u8]) -> Result<(), String> {
        let mut last_parent = None;
        let mut parent_dir = None;
        for entry in list
            .split(|&byte| byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            self.check_entry()?;
            let relative = Path::new(OsStr::from_bytes(entry));
            if !relative
                .components()
                .all(|part| matches!(part, Component::Normal(name) if name != ".git"))
            {
                continue;
            }
            let Some((parent, name)) = relative.parent().zip(relative.file_name()) else {
                continue;
            };
            let path = root.join(relative);
            if self.ignored(&path) {
                continue;
            }
            // Git typically lists neighboring files together. Reuse their
            // directory descriptor, without following a replaced ancestor.
            if last_parent != Some(parent) {
                last_parent = Some(parent);
                parent_dir = directory_at(dir, parent).ok();
            }
            if let Some(directory) = &parent_dir {
                self.file(directory, name, path)?;
            }
        }
        Ok(())
    }

    fn walk(&mut self, root: &Path, dir: &OwnedFd, depth: usize) -> Result<(), String> {
        if self.ignored(root) {
            return Ok(());
        }
        if depth > MAX_DEPTH {
            return Err(format!("Exploration exceeds {MAX_DEPTH} directory levels"));
        }
        let entries = match Dir::read_from(dir) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => {
                return Err(format!("Cannot read {}: {error}", root.display()));
            }
            Err(_) => return Ok(()),
        };
        for entry in entries {
            self.check_entry()?;
            let entry =
                entry.map_err(|error| format!("Cannot read {}: {error}", root.display()))?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            if matches!(
                name.as_bytes(),
                b"." | b".." | b".git" | b".hg" | b".svn" | b".jj"
            ) {
                continue;
            }
            let path = root.join(name);
            if self.ignored(&path) {
                continue;
            }
            let kind = match entry.file_type() {
                FileType::Unknown => match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                    Ok(stat) => FileType::from_raw_mode(stat.st_mode),
                    Err(_) => continue,
                },
                kind => kind,
            };
            match kind {
                FileType::Directory => {
                    if !matches!(name.as_bytes(), b"node_modules" | b"target" | b".venv")
                        && let Ok(child) = openat(dir, name, DIRECTORY, Mode::empty())
                    {
                        self.walk(&path, &child, depth + 1)?;
                    }
                }
                FileType::RegularFile => self.file(dir, name, path)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn ignored(&self, path: &Path) -> bool {
        self.files.contains_key(path)
            || (!self.excluded.is_empty()
                && path.ancestors().any(|path| self.excluded.contains(path)))
    }

    fn check_entry(&mut self) -> Result<(), String> {
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            return Err(format!("Exploration exceeds {MAX_ENTRIES} listing entries"));
        }
        self.check_time()
    }

    fn check_time(&self) -> Result<(), String> {
        if Instant::now() >= self.deadline {
            Err("Source exploration scan exceeded its time limit".into())
        } else {
            Ok(())
        }
    }

    fn file(&mut self, dir: &OwnedFd, name: &OsStr, path: PathBuf) -> Result<(), String> {
        let buffer = self.buffers.get(&path);
        let disk_size = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => {
                u64::try_from(stat.st_size).ok()
            }
            // An already open file can still be read in memory after deletion.
            Err(Errno::NOENT) if buffer.is_some() => None,
            _ => return Ok(()),
        };
        let scanned = if let Some(text) = buffer {
            if text.byte_len() > MAX_FILE_BYTES {
                return Ok(());
            }
            self.bytes += text.byte_len();
            buffer_snapshot(text)
        } else if disk_size.is_some_and(|size| size <= MAX_FILE_BYTES as u64) {
            self.scratch.clear();
            let read = read_disk(dir, name, &mut self.scratch);
            self.bytes += self.scratch.len();
            if read.is_ok() {
                disk_snapshot(&self.scratch)
            } else {
                None
            }
        } else {
            None
        };
        // Fail rather than report a truncated scan as a complete exploration.
        if self.bytes > MAX_SCAN_BYTES {
            return Err("Exploration exceeds a 256 MiB scan budget; narrow the scope".into());
        }
        if let Some(scanned) = scanned {
            if self.files.len() >= MAX_FILES {
                return Err(format!("Exploration exceeds {MAX_FILES} readable files"));
            }
            self.files.insert(path, scanned);
        }
        Ok(())
    }
}

fn absolute_directory(path: &Path) -> rustix::io::Result<OwnedFd> {
    let relative = path.strip_prefix("/").map_err(|_| Errno::INVAL)?;
    let root = open("/", DIRECTORY, Mode::empty())?;
    if relative.as_os_str().is_empty() {
        Ok(root)
    } else {
        directory_at(&root, relative)
    }
}

fn directory_at(anchor: &OwnedFd, path: &Path) -> rustix::io::Result<OwnedFd> {
    let mut directory = None;
    for component in path.components() {
        let Component::Normal(name) = component else {
            return Err(Errno::INVAL);
        };
        let parent = directory.as_ref().unwrap_or(anchor);
        directory = Some(openat(parent, name, DIRECTORY, Mode::empty())?);
    }
    match directory {
        Some(directory) => Ok(directory),
        None => openat(anchor, ".", DIRECTORY, Mode::empty()),
    }
}

fn read_disk(dir: &OwnedFd, name: &OsStr, bytes: &mut Vec<u8>) -> io::Result<()> {
    let fd = openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    // Recheck the opened descriptor: a path can be replaced after statat.
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
        return Err(io::Error::other("not a supported source file"));
    }
    file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(bytes)?;
    Ok(())
}

fn buffer_snapshot(text: &Rope) -> Option<ScannedFile> {
    let len = text.byte_len();
    // Match Document::line_count, including its virtual final line.
    let lines = text.line_len() + usize::from(len == 0 || text.byte(len - 1) == b'\n');
    if lines > MAX_FILE_LINES || text.chunks().any(|chunk| chunk.as_bytes().contains(&0)) {
        return None;
    }
    Some(ScannedFile {
        lines,
        digest: digest(text),
    })
}

fn disk_snapshot(bytes: &[u8]) -> Option<ScannedFile> {
    if bytes.len() > MAX_FILE_BYTES || bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return None;
    }
    let lines = 1 + bytes.iter().filter(|&&byte| byte == b'\n').count();
    (lines <= MAX_FILE_LINES).then(|| ScannedFile {
        lines,
        digest: Sha256::digest(bytes).into(),
    })
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink, process::Command};

    use super::*;
    use crate::document::Document;

    fn temp_root() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        (temp, root)
    }

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {:?}", output.stderr);
    }

    #[test]
    fn disk_and_rope_snapshots_match_document_lines_and_raw_hashes() {
        for text in [
            "",
            "plain",
            "\n",
            "\n\n",
            "a\rb\r",
            "snow ☃\r\n\r\nlast\n",
            &"é\r\n".repeat(8000),
        ] {
            let document = Document::from_text(text);
            let rope = document.snapshot();
            let disk = disk_snapshot(text.as_bytes()).unwrap();
            let memory = buffer_snapshot(&rope).unwrap();
            let expected: [u8; 32] = Sha256::digest(text).into();
            assert_eq!(disk.lines, document.line_count());
            assert_eq!(memory.lines, disk.lines);
            assert_eq!(memory.digest, expected);
            assert_eq!(disk.digest, expected);
        }
        assert_ne!(
            digest(&Rope::from("line\n")),
            digest(&Rope::from("line\r\n"))
        );
        assert!(buffer_snapshot(&Rope::from("inside\0text")).is_none());
        assert!(disk_snapshot(&vec![b'\n'; MAX_FILE_LINES]).is_none());
    }

    #[tokio::test]
    async fn project_includes_tracked_and_nonignored_files_but_not_exclusions() {
        let (_temp, root) = temp_root();
        git(&root, &["init"]);
        fs::write(root.join(".gitignore"), "*.gen\n").unwrap();
        fs::write(root.join("tracked.gen"), "before\n").unwrap();
        git(&root, &["add", "-f", "--", "tracked.gen"]);
        fs::write(root.join("ignored.gen"), "ignored").unwrap();
        fs::write(root.join("untracked\nnotes"), "note").unwrap();
        let non_utf8 = root.join(OsStr::from_bytes(b"nonutf8-\xff"));
        fs::write(&non_utf8, "valid contents").unwrap();
        fs::create_dir(root.join("skip")).unwrap();
        fs::write(root.join("skip/here"), "ignore this directory").unwrap();
        fs::create_dir(root.join("skipped-sibling")).unwrap();
        fs::write(root.join("skipped-sibling/here"), "different directory").unwrap();
        fs::write(root.join("one.txt"), "ignore this file").unwrap();

        let edited = Rope::from("first\r\nsecond\r\n");
        let buffers = BTreeMap::from([
            (root.join("tracked.gen"), edited.clone()),
            (root.join("ignored.gen"), Rope::from("still ignored")),
        ]);
        let excluded = BTreeSet::from([root.join("skip"), root.join("one.txt")]);
        let files = scan(root.clone(), None, buffers, excluded).await.unwrap();
        assert_eq!(files.len(), 5);
        assert_eq!(files[&root.join("tracked.gen")].lines, 3);
        assert_eq!(files[&root.join("tracked.gen")].digest, digest(&edited));
        assert!(files.contains_key(&root.join(".gitignore")));
        assert!(files.contains_key(&root.join("untracked\nnotes")));
        assert!(files.contains_key(&non_utf8));
        assert!(files.contains_key(&root.join("skipped-sibling/here")));
    }

    #[tokio::test]
    async fn git_project_root_can_be_pinned_below_the_checkout() {
        let (_temp, checkout) = temp_root();
        git(&checkout, &["init"]);
        fs::write(checkout.join("outside"), "not in scope").unwrap();
        let root = checkout.join("subdir");
        fs::create_dir(&root).unwrap();
        let tracked = root.join("tracked");
        fs::write(&tracked, "tracked").unwrap();
        git(&checkout, &["add", "--", "subdir/tracked"]);
        let untracked = root.join("untracked");
        fs::write(&untracked, "untracked").unwrap();
        let files = scan(root, None, BTreeMap::new(), BTreeSet::new())
            .await
            .unwrap();
        assert_eq!(files.into_keys().collect::<Vec<_>>(), [tracked, untracked]);
    }

    #[tokio::test]
    async fn explicit_files_can_be_outside_root_without_following_symlinks() {
        let (_temp, root) = temp_root();
        let (_outside_temp, outside) = temp_root();
        let external = outside.join("external");
        fs::write(&external, "outside\n").unwrap();
        symlink(&external, root.join("file-link")).unwrap();
        symlink(&outside, root.join("dir-link")).unwrap();
        let in_memory = root.join("removed");
        let files = scan(
            root.clone(),
            Some(vec![
                root.join("file-link"),
                root.join("dir-link/external"),
                external.clone(),
                external.clone(),
                in_memory.clone(),
            ]),
            BTreeMap::from([
                (root.join("file-link"), Rope::from("not a source file")),
                (
                    root.join("dir-link/external"),
                    Rope::from("not a source file"),
                ),
                (in_memory.clone(), Rope::from("in memory")),
            ]),
            BTreeSet::new(),
        )
        .await
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[&external].lines, 2);
        assert_eq!(files[&in_memory].lines, 1);
    }

    #[tokio::test]
    async fn tracked_directory_replaced_by_symlink_does_not_redirect_scan() {
        let (_temp, root) = temp_root();
        let (_outside_temp, outside) = temp_root();
        git(&root, &["init"]);
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/source"), "original").unwrap();
        git(&root, &["add", "--", "dir/source"]);
        fs::remove_dir_all(root.join("dir")).unwrap();
        fs::write(outside.join("source"), "outside").unwrap();
        symlink(outside, root.join("dir")).unwrap();
        assert!(
            scan(root, None, BTreeMap::new(), BTreeSet::new())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn non_git_walk_skips_binary_invalid_oversized_and_special_files() {
        let (_temp, root) = temp_root();
        fs::write(root.join("nul"), b"a\0b").unwrap();
        fs::write(root.join("invalid"), b"a\xffb").unwrap();
        File::create(root.join("oversized"))
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64 + 1)
            .unwrap();
        use nix::sys::stat::Mode as UnixMode;
        nix::unistd::mkfifo(&root.join("fifo"), UnixMode::S_IRUSR | UnixMode::S_IWUSR).unwrap();
        symlink(&root, root.join("loop")).unwrap();
        fs::create_dir(root.join(".config")).unwrap();
        fs::write(root.join(".config/settings"), "text\r\n").unwrap();
        fs::create_dir(root.join("target")).unwrap();
        fs::write(root.join("target/generated"), "not part of fallback").unwrap();
        let files = scan(root.clone(), None, BTreeMap::new(), BTreeSet::new())
            .await
            .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[&root.join(".config/settings")].lines, 2);
    }

    #[test]
    fn resource_limits_report_failure_instead_of_returning_partial_totals() {
        let mut scanner = Scanner::new(BTreeMap::new(), BTreeSet::new());
        scanner.entries = MAX_ENTRIES;
        assert!(
            scanner
                .check_entry()
                .unwrap_err()
                .contains("listing entries")
        );
        scanner.entries = 0;
        scanner.deadline = Instant::now();
        assert!(scanner.check_entry().unwrap_err().contains("time limit"));

        let (_temp, root) = temp_root();
        let file = root.join("file");
        fs::write(&file, "text").unwrap();
        let mut scanner = Scanner::new(BTreeMap::new(), BTreeSet::new());
        scanner.bytes = MAX_SCAN_BYTES;
        assert!(matches!(
            scanner.scan(&root, Candidates::Explicit(vec![file])),
            Err(error) if error.contains("scan budget")
        ));
    }
}
