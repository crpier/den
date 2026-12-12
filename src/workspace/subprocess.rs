//! Bounded stdin/stdout/stderr for explicitly invoked workspace tools.
use std::{
    ffi::OsStr,
    io,
    path::Path,
    process::{Output, Stdio},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

const MAX_STDERR: usize = 16 * 1024;

/// Keep the recovery path next to a failed launch, including in picker rows.
pub fn tool_start_error(tool: &str, directory: Option<&Path>, error: io::Error) -> io::Error {
    let kind = error.kind();
    if kind != io::ErrorKind::NotFound {
        return io::Error::new(kind, format!("Cannot start {tool}: {error}"));
    }
    if let Some(dir) = directory.filter(|dir| !dir.is_dir()) {
        return io::Error::new(
            kind,
            format!("Cannot start {tool} in {}: {error}", dir.display()),
        );
    }
    let remedy = match tool {
        "git" => "sF lists filesystem files",
        "rg" => "use / in this file or :e PATH",
        "ty" | "rust-analyzer" | "ngserver" | "typescript-language-server" | "cargo" => {
            "Ctrl-Space in Insert completes local words"
        }
        "rustfmt" | "prettier" | "ruff" => "install it and retry gq",
        "wl-paste" | "pbpaste" | "xclip" => "p puts the editor register",
        "pi" => "install it and retry :pi",
        "curl" => "use :e PATH for local files",
        "gio" => "install it and retry the Trash operation",
        "hunspell" => "install it with a dictionary and retry z=",
        _ => return io::Error::new(kind, format!("{tool} not found on PATH")),
    };
    io::Error::new(
        kind,
        format!("{tool} not found on PATH; :health {tool}; {remedy}"),
    )
}

/// Run a child with bounded output; the caller sets its operation's timeout.
pub(super) async fn run(
    tool: &str,
    args: &[impl AsRef<OsStr>],
    directory: &Path,
    input: Option<&[u8]>,
    max_output: usize,
) -> Result<Output, String> {
    run_with_env(tool, args, directory, input, max_output, &[]).await
}

pub(super) async fn run_with_env(
    tool: &str,
    args: &[impl AsRef<OsStr>],
    directory: &Path,
    input: Option<&[u8]>,
    max_output: usize,
    env: &[(&str, &str)],
) -> Result<Output, String> {
    let mut child = Command::new(tool)
        .args(args)
        .envs(env.iter().copied())
        .current_dir(directory)
        .kill_on_drop(true)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| tool_start_error(tool, Some(directory), error).to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{tool}: missing stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("{tool}: missing stderr pipe"))?;
    let stdin = child.stdin.take();
    let write = async {
        if let Some(input) = input {
            let mut stdin = stdin.ok_or_else(|| io::Error::other("missing stdin pipe"))?;
            if let Err(error) = stdin.write_all(input).await
                && error.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(error);
            }
        }
        Ok(())
    };
    let (_, stdout, stderr, status) = tokio::try_join!(
        write,
        bounded(stdout, max_output),
        bounded(stderr, MAX_STDERR),
        child.wait()
    )
    .map_err(|error| format!("{tool}: {error}"))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

async fn bounded(reader: impl AsyncRead + Unpin, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut bytes).await?;
    if bytes.len() > max {
        return Err(io::Error::other("output exceeded its size limit"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn keeps_status_and_streams_separate_and_bounds_output() {
        let directory = Path::new("/");
        let args = ["-c", "printf abc; printf err >&2; exit 2"];
        let output = run("/bin/sh", &args, directory, None, 3).await.unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(output.stdout, b"abc");
        assert_eq!(output.stderr, b"err");
        assert_eq!(
            run("/bin/sh", &args, directory, None, 2).await.unwrap_err(),
            "/bin/sh: output exceeded its size limit"
        );
    }
}
