//! Local clipboard reads and explicit file export. Clipboard writes use the outer terminal.
use std::{io, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

const LIMIT: usize = 16 * 1024 * 1024;

/// Publish only a complete private file, and never replace a file or symlink.
pub fn export(path: &std::path::Path, text: &str) -> io::Result<()> {
    use std::io::Write;

    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    let mut temp = tempfile::NamedTempFile::new_in(parent.unwrap_or(std::path::Path::new(".")))?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn paste_helper() -> (&'static str, &'static [&'static str]) {
    if cfg!(target_os = "macos") {
        ("pbpaste", &[])
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty()) {
        ("wl-paste", &["--no-newline"])
    } else {
        ("xclip", &["-selection", "clipboard", "-out"])
    }
}

pub async fn paste() -> io::Result<Option<String>> {
    tokio::time::timeout(Duration::from_secs(3), read())
        .await
        .map_err(|_| io::Error::other("clipboard helper timed out"))?
        .map(Some)
}

async fn read() -> io::Result<String> {
    let (name, args) = paste_helper();
    let mut child = Command::new(name)
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| den::workspace::tool_start_error(name, None, error))?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other(format!("no stdout pipe for {name}")))?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > LIMIT {
        return Err(io::Error::other("clipboard text exceeds 16 MiB"));
    }
    if !child.wait().await?.success() {
        return Err(io::Error::other(format!("{name} failed")));
    }
    String::from_utf8(bytes).map_err(|_| io::Error::other("clipboard does not contain UTF-8 text"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn clipboard_export_never_clobbers_a_destination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("export.txt");
        let text = "é".repeat(65_536);
        super::export(&path, &text).unwrap();
        assert!(super::export(&path, "other").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }
}
