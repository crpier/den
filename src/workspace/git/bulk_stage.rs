//! Stage a whole buffer without racing another Git writer on the same path.
use super::{
    GitChanges, PATCH_LIMIT, check_saved, checked_git, diff_args, hunk_content, index_blob,
    index_lock::LockedIndex, parse_index_entry, parse_patch,
};
use crop::Rope;
use std::{ffi::OsStr, path::Path};

pub(super) async fn stage(
    root: &Path,
    relative: &Path,
    path: &Path,
    text: Rope,
    expected: &GitChanges,
) -> Result<(), String> {
    let entry = &expected.index;
    check_saved(path.to_owned(), text.clone()).await?;
    let locked = LockedIndex::acquire(root).await?;
    if &index_blob(root, relative.as_os_str()).await? != entry {
        return Err("index changed; try again".into());
    }

    let mut args = vec![OsStr::new("--no-optional-locks")];
    args.extend(diff_args("--unified=0").into_iter().map(OsStr::new));
    args.extend([OsStr::new("--"), relative.as_os_str()]);
    let patch = checked_git(root, &args, None, PATCH_LIMIT).await?;
    let (header, hunks) = parse_patch(&patch, text.line_len());
    let index_prefix = format!("index {}..", entry.oid);
    if !header
        .split(|&b| b == b'\n')
        .any(|line| line.starts_with(index_prefix.as_bytes()))
        || hunks.len() != expected.hunks.len()
        || !hunks.iter().zip(&expected.hunks).all(|(actual, preview)| {
            hunk_content(&patch[actual.patch.clone()])
                == hunk_content(&expected.patch[preview.patch.clone()])
        })
    {
        return Err("index or saved changes no longer match; try again".into());
    }
    if header
        .split(|&b| b == b'\n')
        .any(|line| line.starts_with(b"old mode ") || line.starts_with(b"new mode "))
    {
        return Err("file mode also changed; stage it in Git".into());
    }

    // Apply to a private index seeded by the exact, locked baseline. Never
    // publish a fuzzy application or a conversion of the saved bytes.
    let expected_oid = checked_git(
        root,
        &["hash-object", "--no-filters", "--stdin"],
        Some(text.to_string().as_bytes()),
        128,
    )
    .await?;
    locked
        .git(
            root,
            &[
                "apply",
                "--cached",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ]
            .map(OsStr::new),
            Some(&patch),
        )
        .await?;
    let output = locked
        .git(
            root,
            &[
                OsStr::new("ls-files"),
                OsStr::new("--stage"),
                OsStr::new("-z"),
                OsStr::new("--"),
                relative.as_os_str(),
            ],
            None,
        )
        .await?;
    let updated = parse_index_entry(&output, relative.as_os_str())?;
    if updated.mode != entry.mode
        || Some(updated.oid.as_bytes()) != expected_oid.strip_suffix(b"\n")
    {
        return Err("Git would not stage the exact saved text and mode".into());
    }
    check_saved(path.to_owned(), text).await?;
    locked.publish().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        editing::Input,
        workspace::{Effect, GitStage, Workspace},
    };
    use std::{fs, path::PathBuf};

    const BASE: &str = "before\r\nkeep\r\nold tail";
    const SAVED: &str = "after\r\nkeep\r\nnew tail\r\n";
    const NAME: &str = "dir/bracket[1].txt";

    fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, Workspace) {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["config", "core.autocrlf", "false"]);
        let path = repo.path().join(NAME);
        fs::create_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, BASE).unwrap();
        fs::write(repo.path().join("other.txt"), "staged elsewhere\n").unwrap();
        git(repo.path(), &["add", "."]);
        fs::write(&path, SAVED).unwrap();
        fs::write(repo.path().join("other.txt"), "unstaged elsewhere\n").unwrap();
        let w = Workspace::open(&path).unwrap();
        (repo, path, w)
    }

    async fn refresh(w: &mut Workspace) {
        let refresh = w.git_refresh(w.git_snapshot().unwrap()).unwrap();
        w.finish_git_refresh(refresh.run().await);
    }

    fn request(w: &mut Workspace) -> GitStage {
        let Some(Effect::GitStage(request)) = w.stage_all_git_hunks() else {
            panic!("{}", w.message);
        };
        request
    }

    #[tokio::test]
    async fn stage_all_changes_only_the_target_index_entry() {
        let (repo, path, mut w) = fixture();
        w.handle(Input::Char('j')); // No hunk under the caret.
        refresh(&mut w).await;
        let result = request(&mut w).run().await;
        assert!(result.is_ok(), "{result:?}");
        w.finish_git_stage(result);
        assert_eq!(w.message, "All buffer hunks staged");
        assert_eq!(
            git(repo.path(), &["show", &format!(":{NAME}")]),
            SAVED.as_bytes()
        );
        assert_eq!(fs::read(&path).unwrap(), SAVED.as_bytes());
        assert_eq!(
            git(repo.path(), &["show", ":other.txt"]),
            b"staged elsewhere\n"
        );
        assert_eq!(
            fs::read(repo.path().join("other.txt")).unwrap(),
            b"unstaged elsewhere\n"
        );
        assert!(!repo.path().join(".git/index.lock").exists());
    }

    #[tokio::test]
    async fn stage_all_rejects_git_line_ending_conversion_without_touching_index() {
        let (repo, path, mut w) = fixture();
        git(repo.path(), &["config", "core.autocrlf", "true"]);
        // Force normalization; core.autocrlf alone may keep an existing CRLF blob.
        fs::write(repo.path().join(".gitattributes"), "*.txt text\n").unwrap();
        let index = repo.path().join(".git/index");
        let before = fs::read(&index).unwrap();
        refresh(&mut w).await;
        assert!(request(&mut w).run().await.is_err());
        assert_eq!(fs::read(index).unwrap(), before);
        assert_eq!(fs::read(&path).unwrap(), SAVED.as_bytes());
        assert!(!repo.path().join(".git/index.lock").exists());
    }

    #[tokio::test]
    async fn stage_all_rejects_unsaved_stale_and_locked_targets() {
        let (repo, path, mut w) = fixture();
        w.handle(Input::Char('x'));
        refresh(&mut w).await;
        assert!(w.stage_all_git_hunks().is_none());
        assert!(w.message.contains("Save before staging"));
        w.handle(Input::Char('u'));
        refresh(&mut w).await;
        let stage = request(&mut w);
        fs::write(&path, "external write").unwrap();
        let result = stage.run().await;
        assert!(result.as_ref().unwrap_err().contains("changed on disk"));
        w.finish_git_stage(result);
        fs::write(&path, SAVED).unwrap();
        refresh(&mut w).await;
        let stage = request(&mut w);
        let lock = repo.path().join(".git/index.lock");
        fs::write(&lock, "another Git writer").unwrap();
        let result = stage.run().await;
        assert!(result.as_ref().unwrap_err().contains("cannot lock"));
        assert_eq!(fs::read_to_string(&lock).unwrap(), "another Git writer");
        assert_eq!(
            git(repo.path(), &["show", &format!(":{NAME}")]),
            BASE.as_bytes()
        );
        fs::remove_file(lock).unwrap();
        w.finish_git_stage(result);
        refresh(&mut w).await;
        let stage = request(&mut w);
        // Change only the index mode, with the saved worktree snapshot restored.
        fs::write(&path, BASE).unwrap();
        git(repo.path(), &["update-index", "--chmod=+x", "--", NAME]);
        fs::write(&path, SAVED).unwrap();
        let result = stage.run().await;
        assert_eq!(result.unwrap_err(), "index changed; try again");
        assert_eq!(fs::read(&path).unwrap(), SAVED.as_bytes());
    }
}
