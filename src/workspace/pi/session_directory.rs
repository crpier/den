//! Pi 1.10's RPC state reports the native session path, but not its logical cwd.
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use super::{PiEvent, PiSavedSession};

#[derive(Default)]
pub(super) struct SessionFile {
    pub path: Option<PathBuf>,
    id: Option<String>,
    verified: bool,
}

impl SessionFile {
    pub async fn observe(&mut self, state: &serde_json::Value) -> impl Iterator<Item = PiEvent> {
        let mut events = [None, None, None];
        if let Some(id) = state["sessionId"].as_str().filter(|id| !id.is_empty())
            && self.id.as_deref() != Some(id)
        {
            self.id = Some(id.to_owned());
            self.verified = false;
        }
        if let Some(path) = state["sessionFile"].as_str().map(PathBuf::from)
            && path.is_absolute()
        {
            if self.path.as_ref() != Some(&path) {
                self.path = Some(path.clone());
                self.verified = false;
                events[0] = Some(PiEvent::SessionFile(path.clone()));
            }
            // A prospective path can become a real file without its name changing.
            if !self.verified
                && let Some(header) = read(path).await
                && self
                    .id
                    .as_ref()
                    .zip(header.id.as_ref())
                    .is_none_or(|(reported, saved)| reported == saved)
            {
                events[1] = header.cwd.map(PiEvent::SessionWorkingDirectory);
                if let Some(id) = header.id {
                    self.verified = true;
                    events[2] = Some(PiEvent::SessionSaved(PiSavedSession {
                        path: header.path,
                        id,
                    }));
                }
            }
        }
        events.into_iter().flatten()
    }
}

struct Header {
    path: PathBuf,
    id: Option<String>,
    cwd: Option<PathBuf>,
}

async fn read(path: PathBuf) -> Option<Header> {
    let task = tokio::task::spawn_blocking(move || read_header(&path));
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .ok()?
        .ok()?
}

fn read_header(path: &Path) -> Option<Header> {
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
    Some(Header {
        path,
        id: header["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        cwd: header["cwd"]
            .as_str()
            .map(PathBuf::from)
            .filter(|cwd| cwd.is_absolute()),
    })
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
        assert!(read(path.clone()).await.is_none()); // Prospective file.
        let missing = tmp.path().join("missing");
        let header = json!({"type": "session", "cwd": missing});
        fs::write(&path, format!("{header}\n{{not part of the header}}")).unwrap();
        assert_eq!(
            read(path.clone()).await.and_then(|header| header.cwd),
            Some(missing)
        );
        for record in [
            json!({"type": "session", "cwd": "relative"}),
            json!({"type": "session", "cwd": "/".repeat(64 * 1024)}),
            json!({"type": "message", "cwd": tmp.path()}),
        ] {
            fs::write(&path, format!("{record}\n{header}\n")).unwrap();
            assert_eq!(read(path.clone()).await.and_then(|header| header.cwd), None);
        }
    }

    #[tokio::test]
    async fn reported_path_becomes_resumable_only_with_a_matching_native_header() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("future.jsonl");
        let state = json!({"sessionFile": path, "sessionId": "native-id"});
        let mut file = SessionFile::default();
        assert!(
            matches!(file.observe(&state).await.collect::<Vec<_>>().as_slice(), [PiEvent::SessionFile(reported)] if *reported == path)
        );
        fs::write(
            &path,
            "{\"type\":\"session\",\"id\":\"different-session\"}\n",
        )
        .unwrap();
        assert!(file.observe(&state).await.next().is_none());
        fs::write(&path, "{\"type\":\"session\",\"id\":\"native-id\"}\n").unwrap();
        assert!(
            matches!(file.observe(&state).await.collect::<Vec<_>>().as_slice(), [PiEvent::SessionSaved(saved)] if saved.path == path.canonicalize().unwrap() && saved.id == "native-id")
        );
        assert!(file.observe(&state).await.next().is_none());
    }
}
