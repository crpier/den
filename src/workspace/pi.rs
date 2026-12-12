//! A bounded client for one native Pi RPC conversation. Pi owns persistence.
mod tools;
mod transcript;

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};

use crate::document::{Document, rendered_markdown::render_conversation};
mod metrics;
pub use metrics::PiSessionStats;
use metrics::TurnMetrics;
use transcript::Transcript;

pub(super) const MAX_DRAFT_BYTES: usize = 8 * 1024;
const MAX_RECORD: usize = 16 * 1024 * 1024;
const RPC_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

pub enum PiRequest {
    Open {
        generation: u64,
        directory: PathBuf,
        session: Option<String>,
    },
    Send(String),
    ListModels,
    SetModel(PiModel),
    Name(String),
    Tools(Option<u64>),
    Abort,
    Close,
    Switch(PiResume),
    Quit,
}

pub struct PiResume {
    pub directory: PathBuf,
    pub session: String,
}

pub enum PiAction {
    Send(String),
    ListModels,
    SetModel(PiModel),
    Name(String),
    Tools(Option<u64>),
    Abort,
    Close,
    Switch(PiResume),
    Quit,
    Shutdown,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PiModel {
    provider: String,
    id: String,
}

impl PiModel {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let field = |key| {
            let value = value[key].as_str()?;
            (!value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control))
                .then(|| value.to_owned())
        };
        Some(Self {
            provider: field("provider")?,
            id: field("id")?,
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn label(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

pub struct PiUpdate {
    pub generation: u64,
    pub event: PiEvent,
}

pub enum PiEvent {
    View(Box<Document>),
    Busy,
    Ready,
    Model(Option<PiModel>),
    SessionFile(PathBuf),
    SessionInfo {
        name: Option<String>,
        thinking: Option<String>,
    },
    SessionStats(Option<PiSessionStats>),
    Models(Result<(Vec<PiModel>, Option<PiModel>), String>),
    Accepted,
    Rejected(String),
    DispatchFailed(PiAction),
    Notice(String),
    SwitchRefused {
        reason: String,
        busy: bool,
    },
    SwitchClosed(PiResume),
    Ended(Option<String>),
}

pub async fn run_pi(
    generation: u64,
    directory: PathBuf,
    session: Option<String>,
    actions: mpsc::Receiver<PiAction>,
    updates: mpsc::Sender<PiUpdate>,
) {
    let event = match run(directory, session, actions, &updates, generation).await {
        Ok(Some(target)) => PiEvent::SwitchClosed(target),
        Ok(None) => PiEvent::Ended(None),
        Err(error) => PiEvent::Ended(Some(error.to_string())),
    };
    let _ = updates.send(PiUpdate { generation, event }).await;
}

#[derive(Default)]
struct Turn {
    running: bool,
    compacting: bool,
    settled_before_ack: bool,
    pending: Option<Deadline>,
    abort_pending: bool,
    preflight: Option<PiAction>,
}

struct Deadline {
    at: Option<Instant>,
    operation: &'static str,
}

impl Turn {
    fn expect(&mut self, operation: &'static str) {
        self.pending = Some(Deadline {
            at: Some(Instant::now() + RPC_TIMEOUT),
            operation,
        });
    }

    fn completed(&mut self, operation: &str) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.operation == operation)
        {
            self.pending = None;
            return true;
        }
        false
    }

    fn busy(&self) -> bool {
        self.running || self.compacting || self.pending.is_some()
    }
}

async fn session_arg(directory: &Path, session: &str) -> io::Result<PathBuf> {
    let path = Path::new(session);
    if !session.contains('/') && path.extension().is_none_or(|ext| ext != "jsonl") {
        return Ok(path.to_owned()); // Let Pi resolve native session IDs.
    }
    let path = directory.join(path);
    let metadata = tokio::time::timeout(RPC_TIMEOUT, tokio::fs::metadata(&path))
        .await
        .map_err(|_| io::Error::other("Pi session file check timed out"))?;
    if !metadata.is_ok_and(|metadata| metadata.is_file()) {
        return Err(io::Error::other(format!(
            "Pi session file not found: {}",
            path.display()
        )));
    }
    Ok(path)
}

async fn run(
    directory: PathBuf,
    session: Option<String>,
    mut actions: mpsc::Receiver<PiAction>,
    updates: &mpsc::Sender<PiUpdate>,
    generation: u64,
) -> io::Result<Option<PiResume>> {
    let mut command = Command::new("pi");
    command
        .args(["--mode", "rpc"])
        .current_dir(&directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(session) = session {
        command
            .arg("--session")
            .arg(session_arg(&directory, &session).await?);
    }
    let mut child = command
        .spawn()
        .map_err(|error| super::tool_start_error("pi", Some(&directory), error))?;
    let mut writer = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Missing Pi input pipe"))?;
    let mut reader = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("Missing Pi output pipe"))?,
    );
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Missing Pi diagnostics pipe"))?;
    let mut diagnostic = String::new();
    let mut stderr_open = true;
    let mut scratch = [0; 1024];
    let mut records = Records::default();
    let mut transcript = Transcript::default();
    let mut turn = Turn::default();
    let mut model = None;
    let mut metrics = TurnMetrics::default();
    let mut refresh_stats = false;
    let mut stats_pending: Option<(String, Instant)> = None;
    let mut stats_sequence = 0_u64;
    let mut refresh_saved = true;
    let mut saved_pending = false;
    let mut session_file = None;
    let (saved_tx, mut saved_rx) = mpsc::channel(1);
    let mut redraw = tokio::time::interval(Duration::from_millis(100));
    redraw.set_missed_tick_behavior(MissedTickBehavior::Skip);
    turn.expect("history");
    request(&mut writer, "get_messages", "history").await?;
    let report = |event| updates.send(PiUpdate { generation, event });
    let mut closing = false;
    let mut switch = None;
    while !closing {
        let was_busy = turn.busy();
        tokio::select! {
            _ = wait_until(stats_pending.as_ref().map(|(_, deadline)| *deadline)) => {
                stats_pending = None;
                let _ = report(PiEvent::SessionStats(None)).await;
            }
            Some(saved) = saved_rx.recv() => {
                saved_pending = false;
                if let Ok(saved) = saved { transcript.restore_turns(saved); }
            },
            message = deadline(turn.pending.as_ref()) => {
                if let Some(pending) = &mut turn.pending { pending.at = None; }
                let _ = report(PiEvent::Notice(message.into())).await;
            }
            action = actions.recv() => match action {
                Some(PiAction::Tools(key)) => transcript.change_tools(key),
                Some(PiAction::Name(name)) => {
                    if turn.busy() {
                        let _ = report(PiEvent::Notice("Wait for Pi to settle before naming the session".into())).await;
                    } else {
                        turn.expect("set_session_name");
                        write(&mut writer, json!({"type":"set_session_name","id":"set_session_name","name":name})).await?;
                    }
                }
                Some(PiAction::ListModels) => {
                    if turn.busy() {
                        let _ = report(PiEvent::Models(Err("Wait for Pi to settle before choosing a model".into()))).await;
                    } else {
                        turn.expect("models");
                        request(&mut writer, "get_available_models", "models").await?;
                    }
                }
                Some(PiAction::Switch(target)) => {
                    if turn.busy() {
                        let _ = report(PiEvent::SwitchRefused {
                            reason: "Pi is still working; session kept open".into(),
                            busy: turn.running || turn.compacting,
                        }).await;
                    } else if let Err(error) = session_arg(&target.directory, &target.session).await {
                        let _ = report(PiEvent::SwitchRefused {
                            reason: error.to_string(), busy: false,
                        }).await;
                    } else {
                        turn.preflight = Some(PiAction::Switch(target));
                        turn.expect("preflight");
                        request(&mut writer, "get_state", "preflight").await?;
                    }
                }
                Some(action @ (PiAction::Send(_) | PiAction::Close | PiAction::Quit | PiAction::SetModel(_))) => {
                    if turn.busy() {
                        if matches!(action, PiAction::Send(_)) {
                            let _ = report(PiEvent::Rejected("Pi is still working".into())).await;
                        } else if matches!(action, PiAction::SetModel(_)) {
                            let _ = report(PiEvent::Notice("Pi is still working; model unchanged".into())).await;
                        } else {
                            let _ = report(PiEvent::Busy).await;
                            let _ = report(PiEvent::Notice("Pi is still working; session kept open".into())).await;
                        }
                    } else {
                        turn.preflight = Some(action);
                        turn.expect("preflight");
                        request(&mut writer, "get_state", "preflight").await?;
                    }
                }
                Some(PiAction::Abort) if !turn.abort_pending && turn.busy() => {
                    turn.abort_pending = true;
                    request(&mut writer, "abort", "abort").await?;
                }
                Some(PiAction::Abort) => {},
                Some(PiAction::Shutdown) | None => closing = true,
            },
            _ = redraw.tick() => {
                if transcript.take_changed() {
                    let document = transcript.render(turn.busy())?;
                    if report(PiEvent::View(Box::new(document))).await.is_err() { return Ok(None); }
                }
            }
            size = stderr.read(&mut scratch), if stderr_open => {
                stderr_open = keep_diagnostic(size, &scratch, &mut diagnostic);
            }
            record = records.read(&mut reader) => {
                match record? {
                    Record::Eof => {
                        if stderr_open && let Ok(size) = tokio::time::timeout(Duration::from_millis(100), stderr.read(&mut scratch)).await {
                            keep_diagnostic(size, &scratch, &mut diagnostic);
                        }
                        let reason = if diagnostic.is_empty() { "Pi exited; any unacknowledged draft was kept".into() } else { format!("Pi exited: {diagnostic}") };
                        return Err(io::Error::other(reason));
                    }
                    Record::Oversized(kind) => {
                        if kind == Oversized::History && turn.completed("history") {
                            transcript.omit_history();
                            turn.expect("state");
                            request(&mut writer, "get_state", "state").await?;
                        } else if kind == Oversized::Models && turn.completed("models") {
                            let _ = report(PiEvent::Models(Err("Pi’s model list exceeds Den’s RPC limit".into()))).await;
                        } else {
                            transcript.omit_event();
                        }
                    }
                    Record::Message(message) => {
                        let now = Instant::now();
                        metrics.observe(&message, now);
                        match message["type"].as_str() {
                            Some("response") => {
                                let success = message["success"] == true;
                                let error = || message["error"].as_str().map_or_else(|| "Pi request failed".into(), brief);
                                match message["id"].as_str() {
                                    Some("history") if turn.completed("history") => {
                                        if !success { return Err(io::Error::other(error())); }
                                        transcript.load(&message["data"]["messages"])?;
                                        turn.expect("state");
                                        request(&mut writer, "get_state", "state").await?;
                                    }
                                    Some(id @ ("state" | "preflight")) if turn.completed(id) => {
                                        let action = turn.preflight.take();
                                        if !success {
                                            if matches!(action, Some(PiAction::Switch(_))) {
                                                let _ = report(PiEvent::SwitchRefused {
                                                    reason: format!("Cannot switch Pi sessions: {}", error()),
                                                    busy: turn.running || turn.compacting,
                                                }).await;
                                                continue;
                                            }
                                            return Err(io::Error::other(error()));
                                        }
                                        let data = &message["data"];
                                        let next_model = PiModel::parse(&data["model"]);
                                        let _ = report(PiEvent::SessionInfo {
                                            name: data["sessionName"].as_str().map(brief),
                                            thinking: thinking(&data["model"], &data["thinkingLevel"]),
                                        }).await;
                                        if id == "state" { refresh_stats = true; }
                                        if let Some(path) = saved_session_file(data) {
                                            if session_file.as_ref() != Some(&path) {
                                                let _ = report(PiEvent::SessionFile(path.clone())).await;
                                            }
                                            session_file = Some(path);
                                        }
                                        if model != next_model {
                                            model = next_model;
                                            let _ = report(PiEvent::Model(model.clone())).await;
                                        }
                                        // A probe never clears a known run. Only agent_settled can do that.
                                        turn.running |= message["data"]["isStreaming"] == true
                                            || message["data"]["pendingMessageCount"].as_u64().unwrap_or_default() > 0;
                                        turn.compacting |= message["data"]["isCompacting"] == true;
                                        if turn.busy() {
                                            // Startup/pending → running has no busy edge. Tell the UI anyway.
                                            if matches!(action, Some(PiAction::Send(_))) {
                                                let _ = report(PiEvent::Rejected("Pi is still working".into())).await;
                                            } else if matches!(action, Some(PiAction::SetModel(_))) {
                                                let _ = report(PiEvent::Notice("Pi is still working; model unchanged".into())).await;
                                            } else if matches!(action, Some(PiAction::Switch(_))) {
                                                let _ = report(PiEvent::SwitchRefused {
                                                    reason: "Pi is still working; session kept open".into(), busy: true,
                                                }).await;
                                            } else if action.is_some() {
                                                let _ = report(PiEvent::Notice("Pi is still working; session kept open".into())).await;
                                            }
                                            let _ = report(PiEvent::Busy).await;
                                        } else {
                                            match action {
                                                Some(PiAction::Send(text)) => {
                                                    turn.settled_before_ack = false;
                                                    turn.expect("prompt");
                                                    write(&mut writer, json!({"type":"prompt","id":"prompt","message":text})).await?;
                                                }
                                                Some(PiAction::Close | PiAction::Quit) => closing = true,
                                                Some(PiAction::Switch(target)) => {
                                                    closing = true;
                                                    switch = Some(target);
                                                }
                                                Some(PiAction::SetModel(choice)) => {
                                                    turn.expect("set_model");
                                                    write(&mut writer, json!({"type":"set_model","id":"set_model","provider":choice.provider,"modelId":choice.id})).await?;
                                                }
                                                _ => {},
                                            }
                                        }
                                    }
                                    Some(id) if stats_pending.as_ref().is_some_and(|(key, _)| key == id) => {
                                        stats_pending = None;
                                        if success && let Some(path) = saved_session_file(&message["data"]) {
                                            if session_file.as_ref() != Some(&path) {
                                                let _ = report(PiEvent::SessionFile(path.clone())).await;
                                            }
                                            session_file = Some(path);
                                        }
                                        if !refresh_stats {
                                            let stats = success.then(|| PiSessionStats::parse(&message["data"]));
                                            let _ = report(PiEvent::SessionStats(stats)).await;
                                        }
                                    }
                                    Some("models") if turn.completed("models") => {
                                        let result = if success {
                                            available_models(&message["data"]["models"]).map(|models| (models, model.clone()))
                                        } else { Err(error()) };
                                        let _ = report(PiEvent::Models(result)).await;
                                    }
                                    Some("set_session_name") if turn.completed("set_session_name") => {
                                        if success {
                                            let _ = report(PiEvent::Notice("Pi session named".into())).await;
                                            turn.expect("state");
                                            request(&mut writer, "get_state", "state").await?;
                                        } else {
                                            let _ = report(PiEvent::Notice(format!("Cannot name Pi session: {}", error()))).await;
                                        }
                                    }
                                    Some("set_model") if turn.completed("set_model") => {
                                        if success {
                                            model = PiModel::parse(&message["data"]);
                                            let _ = report(PiEvent::Model(model.clone())).await;
                                            let label = model.as_ref().map_or_else(|| "Pi model changed".into(), |model| format!("Pi model: {}", model.label()));
                                            let _ = report(PiEvent::Notice(label)).await;
                                            turn.expect("state");
                                            request(&mut writer, "get_state", "state").await?;
                                        } else {
                                            let _ = report(PiEvent::Notice(format!("Cannot change Pi model: {}", error()))).await;
                                        }
                                    }
                                    Some("prompt") if turn.completed("prompt") => {
                                        if success {
                                            let _ = report(PiEvent::Accepted).await;
                                            match message["data"]["disposition"].as_str() {
                                                Some("started" | "queued") => turn.running |= !turn.settled_before_ack,
                                                Some("handled") => {
                                                    turn.expect("state");
                                                    request(&mut writer, "get_state", "state").await?;
                                                }
                                                _ => return Err(io::Error::other("Unknown Pi prompt disposition")),
                                            }
                                        } else {
                                            let _ = report(PiEvent::Rejected(error())).await;
                                        }
                                    }
                                    Some("abort") => {
                                        turn.abort_pending = false;
                                        if !success { let _ = report(PiEvent::Notice(error())).await; }
                                    }
                                    _ => {}
                                }
                            }
                            Some("agent_start") => turn.running = true,
                            Some("agent_settled") => {
                                turn.running = false;
                                turn.settled_before_ack = true;
                                transcript.settled();
                                if let Some((at, stats)) = metrics.finish(now, std::time::SystemTime::now()) {
                                    transcript.turn_stats(at, stats);
                                }
                                refresh_stats = true;
                                refresh_saved = true;
                            }
                            Some("compaction_start") => turn.compacting = true,
                            Some("compaction_end") => {
                                turn.compacting = false;
                                refresh_stats = true;
                            }
                            Some("message_start" | "message_end" | "message_update" | "tool_execution_start" | "tool_execution_end") => {
                                if let Some(error) = transcript.observe(&message) {
                                    let _ = report(PiEvent::Notice(error)).await;
                                }
                            }
                            Some("extension_ui_request") => {
                                if matches!(message["method"].as_str(), Some("select" | "confirm" | "input" | "editor"))
                                    && let Some(id) = message["id"].as_str()
                                {
                                    write(&mut writer, json!({"type":"extension_ui_response","id":id,"cancelled":true})).await?;
                                    let _ = report(PiEvent::Notice("Pi extension dialog canceled: use native Pi for interactive extensions".into())).await;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        // A preflight for an idle close must not publish Ready before EOF.
        if !closing && was_busy != turn.busy() {
            let busy = turn.busy();
            let document = transcript.render(busy)?;
            transcript.take_changed();
            if report(PiEvent::View(Box::new(document))).await.is_err() {
                return Ok(None);
            }
            let state = if !busy {
                Some(PiEvent::Ready)
            } else if turn.running || turn.compacting {
                Some(PiEvent::Busy)
            } else {
                None
            };
            if let Some(state) = state
                && report(state).await.is_err()
            {
                return Ok(None);
            }
        }
        // Stats never participate in the serial turn gate. Coalesce refreshes
        // and don't send optional work during a running turn or shutdown.
        if !closing && !turn.busy() && refresh_stats && stats_pending.is_none() {
            refresh_stats = false;
            stats_sequence = stats_sequence.wrapping_add(1);
            let id = format!("stats:{stats_sequence}");
            request(&mut writer, "get_session_stats", &id).await?;
            stats_pending = Some((id, Instant::now() + RPC_TIMEOUT));
        }
        if !closing
            && !turn.busy()
            && stats_pending.is_none()
            && refresh_saved
            && !saved_pending
            && let Some(path) = session_file.clone()
        {
            refresh_saved = false;
            saved_pending = true;
            let tx = saved_tx.clone();
            tokio::task::spawn_blocking(move || {
                let _ = tx.blocking_send(metrics::saved_turns(&path));
            });
        }
    }
    drop(writer);
    // Shutdown hooks may log or emit events. Keep both pipes draining.
    let status = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
        let mut sink = tokio::io::sink();
        let mut err_sink = tokio::io::sink();
        let (status, _, _) = tokio::join!(
            child.wait(),
            tokio::io::copy(&mut reader, &mut sink),
            tokio::io::copy(&mut stderr, &mut err_sink)
        );
        status
    })
    .await
    .map_err(|_| io::Error::other("Pi shutdown timed out; the subprocess was terminated"))??;
    if status.success() {
        Ok(switch)
    } else {
        Err(io::Error::other(format!(
            "Pi did not shut down cleanly ({status})"
        )))
    }
}

fn keep_diagnostic(size: io::Result<usize>, scratch: &[u8], diagnostic: &mut String) -> bool {
    let Ok(size) = size else {
        return false;
    };
    if size == 0 {
        return false;
    }
    if let Some(line) = String::from_utf8_lossy(&scratch[..size])
        .lines()
        .find(|line| !line.trim().is_empty())
    {
        *diagnostic = brief(line);
    }
    true
}

fn saved_session_file(value: &Value) -> Option<PathBuf> {
    value["sessionFile"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn thinking(model: &Value, value: &Value) -> Option<String> {
    if model["reasoning"] != true {
        return None;
    }
    value
        .as_str()
        .filter(|level| {
            matches!(
                *level,
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        })
        .map(str::to_owned)
}

async fn wait_until(at: Option<Instant>) {
    if let Some(at) = at {
        tokio::time::sleep_until(at).await;
    } else {
        std::future::pending().await
    }
}

async fn deadline(pending: Option<&Deadline>) -> &'static str {
    let Some((at, operation)) = pending.and_then(|pending| Some((pending.at?, pending.operation)))
    else {
        return std::future::pending().await;
    };
    tokio::time::sleep_until(at).await;
    match operation {
        "prompt" => "Still waiting for Pi to acknowledge the prompt; nothing was retried",
        "models" | "set_model" => "Still waiting for Pi to answer the model request",
        "set_session_name" => "Still waiting for Pi to acknowledge the session name",
        _ => "Still waiting for Pi to report its state; no further prompt was sent",
    }
}

async fn request(writer: &mut ChildStdin, kind: &str, id: &str) -> io::Result<()> {
    write(writer, json!({"type":kind,"id":id})).await
}

async fn write(writer: &mut ChildStdin, message: Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&message)?;
    bytes.push(b'\n');
    tokio::time::timeout(Duration::from_secs(3), writer.write_all(&bytes))
        .await
        .map_err(|_| io::Error::other("Pi input stalled"))?
}

#[derive(Default)]
struct Records {
    bytes: Vec<u8>,
    oversized: Option<Oversized>,
}

enum Record {
    Eof,
    Message(Value),
    Oversized(Oversized),
}

#[derive(PartialEq, Eq)]
enum Oversized {
    History,
    Models,
    Event,
}

fn available_models(value: &Value) -> Result<Vec<PiModel>, String> {
    let Some(models) = value.as_array() else {
        return Err("Pi returned an invalid model list".into());
    };
    if models.len() > 4096 {
        return Err("Pi’s model list exceeds 4096 entries; use native Pi".into());
    }
    let mut models: Vec<_> = models.iter().filter_map(PiModel::parse).collect();
    models.sort_unstable();
    models.dedup();
    Ok(models)
}

impl Records {
    async fn read(&mut self, reader: &mut BufReader<ChildStdout>) -> io::Result<Record> {
        loop {
            let chunk = reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok(Record::Eof);
            }
            let lf = chunk.iter().position(|&b| b == b'\n');
            let take = lf.map_or(chunk.len(), |i| i + 1);
            if self.oversized.is_none() {
                if self.bytes.len() + take > MAX_RECORD {
                    // Pi 1.7 writes the compact response header before the payload.
                    let prefix = &self.bytes[..self.bytes.len().min(160)];
                    let has =
                        |header: &[u8]| prefix.windows(header.len()).any(|part| part == header);
                    self.oversized = Some(if has(b"\"command\":\"get_messages\"") {
                        Oversized::History
                    } else if has(b"\"command\":\"get_available_models\"") {
                        Oversized::Models
                    } else {
                        Oversized::Event
                    });
                    self.bytes.clear();
                } else {
                    self.bytes.extend_from_slice(&chunk[..take]);
                }
            }
            reader.consume(take);
            if lf.is_some() {
                if let Some(kind) = self.oversized.take() {
                    return Ok(Record::Oversized(kind));
                }
                let result = serde_json::from_slice(&self.bytes)
                    .map(Record::Message)
                    .map_err(|_| {
                        io::Error::other(format!(
                            "Invalid Pi RPC record: {}",
                            brief(&String::from_utf8_lossy(
                                &self.bytes[..self.bytes.len().min(512)]
                            ))
                        ))
                    });
                self.bytes.clear();
                return result;
            }
        }
    }
}

fn brief(text: &str) -> String {
    text.chars()
        .take(240)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

pub(super) fn starting() -> io::Result<Document> {
    render_conversation(["# Pi\n\nStarting Pi…"])
}
