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

/// Explicitly request an image MIME type. Bracketed paste and `:paste` stay text-only.
pub async fn paste_image(limit: usize) -> io::Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(3), read_image(limit))
        .await
        .map_err(|_| io::Error::other("clipboard image helper timed out"))?
}

async fn read_image(limit: usize) -> io::Result<Vec<u8>> {
    let too_large = "clipboard image exceeds 8 MiB";
    if cfg!(target_os = "macos") {
        // Request bytes, not path or text representations. Write them directly
        // to stdout rather than asking osascript to print a data description.
        let script = "ObjC.import('AppKit');
            const board = $.NSPasteboard.generalPasteboard;
            for (const type of ['public.png', 'public.jpeg']) {
                const data = board.dataForType(type);
                if (!data.isNil() && data.length > 0) {
                    $.NSFileHandle.fileHandleWithStandardOutput.writeData(data);
                    break;
                }
            }";
        let (success, bytes) = read_helper(
            "osascript",
            &["-l", "JavaScript", "-e", script],
            limit,
            too_large,
        )
        .await?;
        if !success {
            return Err(io::Error::other(
                "osascript could not read the image clipboard",
            ));
        }
        if !bytes.is_empty() {
            return Ok(bytes);
        }
        Err(io::Error::other("clipboard has no PNG or JPEG image"))
    } else if paste_helper().0 == "wl-paste" {
        read_mime_image("wl-paste", &["--no-newline", "--type"], limit).await
    } else {
        read_mime_image(
            "xclip",
            &["-selection", "clipboard", "-out", "-target"],
            limit,
        )
        .await
    }
}

async fn read_mime_image(name: &str, prefix: &[&str], limit: usize) -> io::Result<Vec<u8>> {
    let mut args = prefix.to_vec();
    for mime in ["image/png", "image/jpeg"] {
        args.push(mime);
        let (success, bytes) =
            read_helper(name, &args, limit, "clipboard image exceeds 8 MiB").await?;
        if success && !bytes.is_empty() {
            return Ok(bytes);
        }
        args.pop();
    }
    Err(io::Error::other("clipboard has no PNG or JPEG image"))
}

async fn read() -> io::Result<String> {
    let (name, args) = paste_helper();
    let (success, bytes) = read_helper(name, args, LIMIT, "clipboard text exceeds 16 MiB").await?;
    if !success {
        return Err(io::Error::other(format!("{name} failed")));
    }
    String::from_utf8(bytes).map_err(|_| io::Error::other("clipboard does not contain UTF-8 text"))
}

async fn read_helper(
    name: &str,
    args: &[&str],
    limit: usize,
    too_large: &'static str,
) -> io::Result<(bool, Vec<u8>)> {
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
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        return Err(io::Error::other(too_large));
    }
    Ok((child.wait().await?.success(), bytes))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn clipboard_helper_preserves_binary_bytes_and_caps_stdout() {
        let (success, bytes) =
            super::read_helper("sh", &["-c", "printf '\\000\\377\\012'"], 3, "too large")
                .await
                .unwrap();
        assert!(success);
        assert_eq!(bytes, [0, 255, 10]);
        let error = super::read_helper("sh", &["-c", "printf 1234"], 3, "too large")
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "too large");
    }

    #[tokio::test]
    async fn image_clipboard_requests_png_before_trying_jpeg_and_never_asks_for_text() {
        for (command, expected) in [
            (
                "case \"$0\" in image/png) printf png;; *) exit 1;; esac",
                "png",
            ),
            (
                "case \"$0\" in image/jpeg) printf jpeg;; *) exit 1;; esac",
                "jpeg",
            ),
            (
                "case \"$0\" in image/png) printf png;; image/jpeg) printf jpeg;; esac",
                "png",
            ),
        ] {
            let bytes = super::read_mime_image("sh", &["-c", command], 8)
                .await
                .unwrap();
            assert_eq!(bytes, expected.as_bytes());
        }
        let error = super::read_mime_image("sh", &["-c", "exit 1"], 8)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "clipboard has no PNG or JPEG image");
    }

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
