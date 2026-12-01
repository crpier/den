//! Bounded JSON-RPC framing for the language server's stdio connection.
use super::{EventStreams, Events, Language};
use serde_json::{Value, json};
use std::{
    io,
    path::Path,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{Mutex, mpsc, watch},
    task::JoinHandle,
};

const MAX_HEADER: usize = 8 * 1024;
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

type Writer = Arc<Mutex<ChildStdin>>;

pub(super) struct Connection {
    child: Child,
    writer: Writer,
    reader: JoinHandle<()>,
    replies: mpsc::Receiver<io::Result<Value>>,
    ready: watch::Receiver<Option<bool>>,
    pub(super) semantic_refresh: watch::Receiver<()>,
    pub(super) events: watch::Sender<Events>,
    next: u64,
}

impl Connection {
    pub fn spawn(language: Language, root: &Path, streams: &EventStreams) -> io::Result<Self> {
        let (program, args) = language.command();
        let mut command = Command::new(program);
        command.args(args);
        if language == Language::Angular {
            command.args(crate::angular::probe_arguments()?);
        }
        let mut child = command
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    io::Error::new(error.kind(), format!("{program} not found on PATH"))
                } else {
                    io::Error::new(error.kind(), format!("cannot start {program}: {error}"))
                }
            })?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other(format!("no stdin pipe for {program}")))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other(format!("no stdout pipe for {program}")))?;
        let writer = Arc::new(Mutex::new(input));
        let (tx, replies) = mpsc::channel(1);
        let (status, ready) = watch::channel(None);
        let (refresh, semantic_refresh) = watch::channel(());
        // A new server gets a new stream: late events from the old reader cannot affect it.
        let (events, snapshot) = watch::channel(Events::default());
        streams.send_replace(Some(snapshot));
        let reader = tokio::spawn(read_messages(
            BufReader::new(output),
            Arc::clone(&writer),
            tx,
            status,
            refresh,
            events.clone(),
        ));
        Ok(Self {
            child,
            writer,
            reader,
            replies,
            ready,
            semantic_refresh,
            events,
            next: 0,
        })
    }

    pub fn closed(&self) -> bool {
        self.reader.is_finished()
    }

    pub(super) fn readiness(&self) -> &watch::Receiver<Option<bool>> {
        &self.ready
    }

    pub async fn ready(&mut self) -> io::Result<()> {
        // Standalone test servers and older versions may not send this extension.
        if self.ready.borrow().is_none()
            && tokio::time::timeout(Duration::from_millis(750), self.ready.changed())
                .await
                .is_err()
        {
            return Ok(());
        }
        self.ready
            .wait_for(|value| *value == Some(true))
            .await
            .map(|_| ())
            .map_err(|_| io::Error::other("rust-analyzer exited before indexing the workspace"))
    }

    pub async fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
        let id = self.start_request(method, params).await?;
        self.reply(id).await
    }

    pub async fn start_request(&mut self, method: &str, params: Value) -> io::Result<u64> {
        self.next += 1;
        let id = self.next;
        send(
            &self.writer,
            json!({"jsonrpc":"2.0", "id": id, "method":method, "params":params}),
        )
        .await?;
        Ok(id)
    }

    pub async fn reply(&mut self, id: u64) -> io::Result<Value> {
        let mut response = loop {
            let response = self
                .replies
                .recv()
                .await
                .ok_or_else(|| io::Error::other("language server stopped responding"))??;
            match response["id"].as_u64() {
                Some(value) if value == id => break response,
                Some(value) if value < id => continue, // A canceled background request.
                _ => return Err(io::Error::other("unexpected language server response ID")),
            }
        };
        if let Some(result) = response
            .as_object_mut()
            .and_then(|object| object.remove("result"))
        {
            return Ok(result);
        }
        let message = response["error"]["message"]
            .as_str()
            .unwrap_or("invalid language server response");
        let kind = if matches!(response["error"]["code"].as_i64(), Some(-32802..=-32800)) {
            io::ErrorKind::Interrupted
        } else {
            io::ErrorKind::InvalidInput
        };
        Err(io::Error::new(
            kind,
            message.chars().take(240).collect::<String>(),
        ))
    }

    pub async fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        send(
            &self.writer,
            json!({"jsonrpc":"2.0", "method":method, "params":params}),
        )
        .await
    }

    pub async fn wait(&mut self) -> io::Result<()> {
        self.child.wait().await.map(|_| ())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

async fn send(writer: &Writer, value: Value) -> io::Result<()> {
    let body = serde_json::to_vec(&value).map_err(io::Error::other)?;
    if body.len() > MAX_MESSAGE {
        return Err(io::Error::other("LSP request is too large"));
    }
    let mut writer = writer.lock().await;
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    writer.write_all(&body).await?;
    writer.flush().await
}

async fn read_messages(
    mut input: impl AsyncBufRead + Unpin,
    writer: Writer,
    tx: mpsc::Sender<io::Result<Value>>,
    status: watch::Sender<Option<bool>>,
    refresh: watch::Sender<()>,
    events: watch::Sender<Events>,
) {
    loop {
        let value = match read_message(&mut input).await {
            Ok(value) => value,
            Err(error) => {
                events.send_replace(Events::default());
                let _ = tx.send(Err(error)).await;
                return;
            }
        };
        if let Some(method) = value["method"].as_str() {
            if method == "experimental/serverStatus" {
                if let Some(ready) = value["params"]["quiescent"].as_bool() {
                    status.send_replace(Some(ready));
                }
                continue;
            }
            if method == "$/progress" && value.get("id").is_none() {
                events.send_if_modified(|state| {
                    state.progress.update(&value["params"], Instant::now())
                });
            } else if method == "textDocument/publishDiagnostics" && value.get("id").is_none() {
                let publication = events.borrow().diagnostics.prepare(&value["params"]);
                if let Some(publication) = publication {
                    // Decode away from the watch lock; the sync task may advance the file meanwhile.
                    let decoded = publication.decode();
                    events.send_if_modified(|state| state.diagnostics.publish(decoded));
                }
            }
            // Reply to server requests even while idle.
            if let Some(id) = value.get("id") {
                let response = match method {
                    "workspace/configuration" => {
                        let items = value["params"]["items"].as_array().map_or(0, Vec::len);
                        json!({"jsonrpc":"2.0", "id": id, "result": vec![Value::Null; items.min(1024)]})
                    }
                    "workspace/semanticTokens/refresh" | "window/workDoneProgress/create" => {
                        json!({"jsonrpc":"2.0", "id": id, "result": null})
                    }
                    _ => {
                        json!({"jsonrpc":"2.0", "id": id, "error":{"code":-32601,"message":"Method not supported"}})
                    }
                };
                if send(&writer, response).await.is_err() {
                    events.send_replace(Events::default());
                    return;
                }
                if method == "workspace/semanticTokens/refresh" {
                    refresh.send_replace(());
                }
            }
        } else if tx.send(Ok(value)).await.is_err() {
            return;
        }
    }
}

async fn read_message(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Value> {
    let mut length = None;
    let mut remaining = MAX_HEADER;
    loop {
        let mut header = Vec::new();
        let read = (&mut *input)
            .take(remaining as u64)
            .read_until(b'\n', &mut header)
            .await?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "language server closed its output",
            ));
        }
        remaining -= read;
        if !header.ends_with(b"\r\n") || remaining == 0 {
            return Err(io::Error::other("invalid or oversized LSP header"));
        }
        if header == b"\r\n" {
            break;
        }
        let header = std::str::from_utf8(&header).map_err(io::Error::other)?;
        let (name, value) = header
            .split_once(':')
            .ok_or_else(|| io::Error::other("invalid LSP header field"))?;
        if name.eq_ignore_ascii_case("Content-Length") {
            let size = value.trim().parse::<usize>().map_err(io::Error::other)?;
            if length.replace(size).is_some() {
                return Err(io::Error::other("duplicate LSP length"));
            }
        }
    }
    let length = length
        .filter(|size| *size <= MAX_MESSAGE)
        .ok_or_else(|| io::Error::other("missing or oversized LSP message length"))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_are_byte_counted_and_headers_are_bounded() {
        let body = "{\"text\":\"界😀\"}";
        let transcript = format!(
            "content-length: {}\r\n\r\n{}Content-Length: 4\r\n\r\nnull",
            body.len(),
            body
        );
        let mut bytes = transcript.as_bytes();
        assert_eq!(
            read_message(&mut bytes).await.unwrap(),
            json!({"text":"界😀"})
        );
        assert_eq!(read_message(&mut bytes).await.unwrap(), Value::Null);
        for malformed in [
            format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1),
            format!("{}\r\n", "a".repeat(MAX_HEADER + 1)),
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\n0".to_owned(),
        ] {
            assert!(read_message(&mut malformed.as_bytes()).await.is_err());
        }
    }
}
