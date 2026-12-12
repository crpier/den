//! Pi 1.10's RPC state reports the native session path, but not its logical cwd.
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) async fn read(path: PathBuf) -> Option<PathBuf> {
    // At most one bounded header read per reported session file. A fresh
    // session can report its future path before writing anything to disk.
    let task = tokio::task::spawn_blocking(move || read_header(&path));
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .ok()?
        .ok()?
}

fn read_header(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    let file = crate::state_file::open_regular(OpenOptions::new().read(true), &path).ok()?;
    let mut line = Vec::new();
    BufReader::new(file)
        .take(64 * 1024)
        .read_until(b'\n', &mut line)
        .ok()?;
    if !line.ends_with(b"\n") {
        return None;
    }
    let header: serde_json::Value = serde_json::from_slice(&line).ok()?;
    if header["type"] != "session" {
        return None;
    }
    header["cwd"]
        .as_str()
        .map(PathBuf::from)
        .filter(|cwd| cwd.is_absolute())
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Stdio};

    use serde_json::json;
    use tokio::{process::Command, sync::mpsc, time::timeout};

    use super::*;
    use crate::workspace::{PiAction, PiEvent, pi::run_child};

    #[tokio::test]
    async fn startup_get_state_reports_the_native_cwd_before_ready() {
        let launch = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let storage = tempfile::tempdir().unwrap();
        let path = storage.path().join("session.jsonl");
        let header = json!({"type":"session", "cwd": outside.path(), "id":"fixture"});
        fs::write(&path, format!("{header}\n")).unwrap();
        let child = Command::new("python3")
            .arg("-ISc")
            .arg(
                r#"
import json, sys

for line in sys.stdin:
    request = json.loads(line)
    command = request["type"]
    data = {"messages": []} if command == "get_messages" else {"sessionFile": sys.argv[1]}
    print(json.dumps({"id": request["id"], "type": "response", "command": command,
                      "success": True, "data": data}), flush=True)
"#,
            )
            .arg(path)
            .current_dir(launch.path())
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (actions, inbox) = mpsc::channel(8);
        let (outbox, mut updates) = mpsc::channel(16);
        let worker = tokio::spawn(async move { run_child(child, inbox, &outbox, 1).await });
        let reported = timeout(Duration::from_secs(3), async {
            let mut reported = None;
            while let Some(update) = updates.recv().await {
                match update.event {
                    PiEvent::SessionWorkingDirectory(cwd) => reported = Some(cwd),
                    PiEvent::Ready => return reported,
                    _ => {}
                }
            }
            None
        })
        .await
        .unwrap();
        assert_eq!(reported.as_deref(), Some(outside.path()));
        actions.send(PiAction::Shutdown).await.unwrap();
        worker.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn bounded_header_reads_never_substitute_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("history.jsonl");
        assert_eq!(read(path.clone()).await, None); // Prospective file.
        let missing = tmp.path().join("missing");
        let header = json!({"type": "session", "cwd": missing});
        fs::write(&path, format!("{header}\n{{not part of the header}}")).unwrap();
        assert_eq!(read(path.clone()).await, Some(missing));
        for record in [
            json!({"type": "session", "cwd": "relative"}),
            json!({"type": "session", "cwd": "/".repeat(64 * 1024)}),
            json!({"type": "message", "cwd": tmp.path()}),
        ] {
            fs::write(&path, format!("{record}\n{header}\n")).unwrap();
            assert_eq!(read(path.clone()).await, None);
        }
    }
}
