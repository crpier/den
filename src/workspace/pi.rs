//! A bounded client for one native Pi RPC conversation. Pi owns persistence.
mod commands;
mod compaction;
mod controls;
mod delivery;
mod history_leaf;
pub(in crate::workspace) mod interaction;
mod session_directory;
mod tools;
pub(super) mod transcript;

pub use commands::{PiCommandKind, PiDiscoveredCommand};
use controls::{ControlReply, thinking_level};
pub use controls::{PiControl, PiThinkingLevels};
use delivery::{ContextAfterCompaction, ProbeState, remote_queue, verified_idle};
pub use delivery::{PiDelivery, PiDeliveryKind, PiMessage};

use interaction::{Dialog, ExtensionEvent};
pub use interaction::{PiAnswer, PiNoticeLevel, PiQuestion, PiQuestionKind, PiReply};

use history_leaf::{LeafQuery, valid_entry_id};

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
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
    DiscoverCommands(u64),
    Open {
        generation: u64,
        directory: PathBuf,
        session: Option<String>,
    },
    Control(PiControl),
    Deliver(PiDelivery),
    CompactCheck {
        id: u64,
        since: u64,
    },
    Compact {
        id: u64,
        instructions: String,
        since: u64,
    },
    Send(String),
    ListModels,
    SetModel(PiModel),
    Name(String),
    HistoryLeaf {
        request: u64,
        since: String,
    },
    Tools(Option<u64>),
    ToggleThinking,
    Reply(PiReply),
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
    DiscoverCommands(u64),
    Control(PiControl),
    Deliver(PiDelivery),
    CompactCheck {
        id: u64,
        since: u64,
    },
    Compact {
        id: u64,
        instructions: String,
        since: u64,
    },
    Send(String),
    ListModels,
    SetModel(PiModel),
    Name(String),
    HistoryLeaf {
        request: u64,
        since: String,
    },
    Tools(Option<u64>),
    ToggleThinking,
    Reply(PiReply),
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
    image_input: bool,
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
            image_input: value["input"]
                .as_array()
                .is_some_and(|inputs| inputs.iter().any(|input| input == "image")),
        })
    }

    pub(crate) fn accepts_images(&self) -> bool {
        self.image_input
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
    Commands {
        request: u64,
        result: Result<Vec<PiDiscoveredCommand>, String>,
    },
    View(Box<Document>),
    Busy,
    Ready,
    Model(Option<PiModel>),
    SessionFile(PathBuf),
    SessionWorkingDirectory(PathBuf),
    HistoryLeaf {
        request: u64,
        result: Result<Option<String>, String>,
    },
    SessionInfo {
        id: Option<String>,
        name: Option<String>,
        thinking: Option<String>,
    },
    SessionStats(Option<PiSessionStats>),
    Models(Result<(Vec<PiModel>, Option<PiModel>), String>),
    ThinkingLevels(Result<PiThinkingLevels, String>),
    FreshSession {
        previous_file: Option<PathBuf>,
    },
    Queue {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    Delivered {
        id: u64,
        result: Result<(), String>,
    },
    FollowUpDeferred(u64),
    CompactChecked {
        id: u64,
        result: Result<bool, String>,
    },
    CompactDeferred(u64),
    CompactFinished {
        id: u64,
        result: Result<(), String>,
    },
    ContextCompacted {
        estimated: Option<u64>,
        window: Option<u64>,
        automatic: u64,
    },
    Accepted,
    Rejected(String),
    DispatchFailed(PiAction),
    Notice(String),
    Feedback {
        level: PiNoticeLevel,
        message: String,
    },
    ExtensionStatus {
        key: String,
        text: Option<String>,
    },
    Retry {
        active: Option<String>,
        level: PiNoticeLevel,
        message: String,
    },
    Question(PiQuestion),
    QuestionClosed {
        sequence: u64,
        timed_out: bool,
    },
    SwitchRefused {
        reason: String,
        busy: bool,
    },
    SwitchClosed(PiResume),
    CloseRefused {
        reason: String,
        busy: bool,
    },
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
    remote_pending: bool,
    settled_before_ack: bool,
    pending: Option<Deadline>,
    abort_pending: Option<String>,
    preflight: Option<(String, PiAction)>,
    prompt: Option<(String, Option<u64>)>,
    compact: Option<ManualCompact>,
    steer: Option<Steering>,
    sequence: u64,
    dialog: Dialog,
}

struct ManualCompact {
    wire: String,
    id: u64,
    end: Option<compaction::End>,
}

struct Steering {
    wire: String,
    id: u64,
    deadline: Option<Instant>,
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

    fn active(&self) -> bool {
        self.running || self.compacting || self.dialog.active()
    }

    fn busy(&self) -> bool {
        self.active() || self.remote_pending || self.pending.is_some() || self.steer.is_some()
    }

    fn wire_id(&mut self, operation: &str) -> String {
        self.sequence += 1;
        format!("{operation}:{}", self.sequence)
    }

    async fn preflight(&mut self, writer: &mut ChildStdin, action: PiAction) -> io::Result<()> {
        let wire = self.wire_id("preflight");
        request(writer, "get_state", &wire).await?;
        self.preflight = Some((wire, action));
        self.expect("preflight");
        Ok(())
    }

    async fn prompt(
        &mut self,
        writer: &mut ChildStdin,
        mut command: Value,
        id: Option<u64>,
    ) -> io::Result<()> {
        let wire = self.wire_id("prompt");
        command["id"] = json!(wire);
        self.settled_before_ack = false;
        self.prompt = Some((wire, id));
        self.expect("prompt");
        write(writer, command).await
    }

    fn resume_command_timeout(&mut self) {
        if let Some(pending) = &mut self.pending
            && pending.at.is_some()
        {
            pending.at = Some(Instant::now() + RPC_TIMEOUT);
        }
        if let Some(steer) = &mut self.steer
            && steer.deadline.is_some()
        {
            steer.deadline = Some(Instant::now() + RPC_TIMEOUT);
        }
    }
}

fn delivery_refused(action: PiAction, reason: String, busy: bool) -> PiEvent {
    match action {
        PiAction::Deliver(delivery) if busy && delivery.kind == PiDeliveryKind::FollowUp => {
            PiEvent::FollowUpDeferred(delivery.id)
        }
        PiAction::Deliver(delivery) => PiEvent::Delivered {
            id: delivery.id,
            result: Err(reason),
        },
        PiAction::CompactCheck { id, .. } if busy => PiEvent::CompactDeferred(id),
        PiAction::CompactCheck { id, .. } => PiEvent::CompactChecked {
            id,
            result: Err(reason),
        },
        PiAction::Switch(_) => PiEvent::SwitchRefused { reason, busy },
        PiAction::Close | PiAction::Quit => PiEvent::CloseRefused { reason, busy },
        PiAction::Control(control) => controls::failure(control, &reason, busy),
        PiAction::Send(_) => PiEvent::Rejected(reason),
        _ => PiEvent::Notice(reason),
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
    actions: mpsc::Receiver<PiAction>,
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
    let child = command
        .spawn()
        .map_err(|error| super::tool_start_error("pi", Some(&directory), error))?;
    run_child(child, actions, updates, generation).await
}

async fn run_child(
    mut child: Child,
    mut actions: mpsc::Receiver<PiAction>,
    updates: &mpsc::Sender<PiUpdate>,
    generation: u64,
) -> io::Result<Option<PiResume>> {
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
    let mut context = ContextAfterCompaction::default();
    let mut metrics = TurnMetrics::default();
    let mut refresh_stats = false;
    let mut stats_pending: Option<(String, Instant)> = None;
    let mut stats_sequence = 0_u64;
    let mut commands_pending: Option<(u64, String, Instant)> = None;
    let mut leaf_query: Option<LeafQuery> = None;
    let mut refresh_saved = true;
    let mut saved_pending = false;
    let mut session_file = None;
    let (mut saved_tx, mut saved_rx) = mpsc::channel(1);
    let mut pending_control: Option<(String, PiControl, Option<String>)> = None;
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
            _ = wait_until(leaf_query.as_ref().map(|query| query.deadline)) => {
                if let Some(query) = leaf_query.take() {
                    let _ = report(query.timed_out()).await;
                }
            }
            _ = wait_until(commands_pending.as_ref().map(|(_, _, deadline)| *deadline)) => {
                if let Some((request, _, _)) = commands_pending.take() {
                    let _ = report(PiEvent::Commands { request, result: Err("Pi did not answer command discovery".into()) }).await;
                }
            }
            _ = wait_until(stats_pending.as_ref().map(|(_, deadline)| *deadline)) => {
                stats_pending = None;
                if !context.awaiting_usage {
                    let _ = report(PiEvent::SessionStats(None)).await;
                }
            }
            _ = wait_until(turn.steer.as_ref().and_then(|steer| steer.deadline)), if !turn.dialog.active() => {
                if let Some(steer) = &mut turn.steer { steer.deadline = None; }
                let _ = report(PiEvent::Feedback { level: PiNoticeLevel::Warning, message: "Pi has not acknowledged the steer; delivery is uncertain and nothing was retried".into() }).await;
            }
            Some(saved) = saved_rx.recv() => {
                saved_pending = false;
                if let Ok(saved) = saved { transcript.restore_turns(saved); }
            },
            _ = wait_until(turn.dialog.deadline()) => {
                if let Some((sequence, response)) = turn.dialog.cancel() {
                    write(&mut writer, response).await?;
                    turn.resume_command_timeout();
                    let _ = report(PiEvent::QuestionClosed { sequence, timed_out: true }).await;
                }
            }
            message = deadline(turn.pending.as_ref()), if !turn.dialog.active() => {
                if let Some((_, PiAction::CompactCheck { id, .. })) = &turn.preflight {
                    // The read-only probe never wrote a compact command. Its expired ID
                    // can be retired without treating delivery as uncertain.
                    let id = *id;
                    turn.preflight = None;
                    turn.pending = None;
                    let _ = report(PiEvent::CompactChecked { id, result: Err("Pi did not confirm idle state before timeout".into()) }).await;
                } else {
                    if let Some(pending) = &mut turn.pending { pending.at = None; }
                    let _ = report(PiEvent::Notice(message.into())).await;
                }
            }
            action = actions.recv() => match action {
                Some(PiAction::HistoryLeaf { request, since }) => {
                    let query = LeafQuery::new(turn.wire_id("history-leaf"), request);
                    if !valid_entry_id(&since) {
                        let _ = report(query.finish(Err("Invalid saved Pi entry ID".into()))).await;
                    } else {
                        if let Some(old) = leaf_query.take() {
                            let _ = report(old.finish(Err("Superseded by another Pi history query".into()))).await;
                        }
                        match write(&mut writer, query.command(&since)).await {
                            Ok(()) => leaf_query = Some(query),
                            Err(error) => { let _ = report(query.finish(Err(error.to_string()))).await; }
                        }
                    }
                }
                Some(PiAction::Tools(key)) => {
                    transcript.change_tools(key);
                    if key.is_none() {
                        let feedback = transcript.tool_display_feedback();
                        let _ = report(PiEvent::Notice(format!("{feedback} (live)"))).await;
                    }
                }
                Some(PiAction::DiscoverCommands(sequence)) => {
                    let wire = format!("commands:{sequence}");
                    request(&mut writer, "get_commands", &wire).await?;
                    commands_pending = Some((sequence, wire, Instant::now() + RPC_TIMEOUT));
                }
                Some(PiAction::ToggleThinking) => {
                    transcript.toggle_thinking();
                    let feedback = transcript.thinking_display_feedback();
                    let _ = report(PiEvent::Notice(format!("{feedback} (live)"))).await;
                }
                Some(PiAction::Reply(reply)) => {
                    // Even if select! picks the input before the elapsed timer, don't send it.
                    let timed_out = turn.dialog.expired(Instant::now());
                    let response = if timed_out { turn.dialog.cancel() } else { turn.dialog.answer(generation, reply) };
                    if let Some((sequence, response)) = response {
                        write(&mut writer, response).await?;
                        turn.resume_command_timeout();
                        let _ = report(PiEvent::QuestionClosed { sequence, timed_out }).await;
                    }
                }
                Some(PiAction::Name(name)) => {
                    if turn.busy() {
                        let _ = report(PiEvent::Notice("Wait for Pi to settle before naming the session".into())).await;
                    } else {
                        turn.preflight(&mut writer, PiAction::Name(name)).await?;
                    }
                }
                Some(PiAction::Control(control)) => {
                    if turn.busy() {
                        let busy = turn.active() || turn.remote_pending;
                        let _ = report(controls::failure(control, "Pi is busy", busy)).await;
                    } else {
                        turn.preflight(&mut writer, PiAction::Control(control)).await?;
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
                            busy: turn.active(),
                        }).await;
                    } else if let Err(error) = session_arg(&target.directory, &target.session).await {
                        let _ = report(PiEvent::SwitchRefused {
                            reason: error.to_string(), busy: false,
                        }).await;
                    } else {
                        turn.preflight(&mut writer, PiAction::Switch(target)).await?;
                    }
                }
                Some(PiAction::Deliver(delivery)) if delivery.kind == PiDeliveryKind::Steer => {
                    let allowed = if !turn.running || turn.compacting || turn.steer.is_some() {
                        Err("No active Pi turn can accept this steer")
                    } else {
                        delivery.message.validate_model(model.as_ref())
                    };
                    if let Err(reason) = allowed {
                        let _ = report(PiEvent::Delivered { id: delivery.id, result: Err(reason.into()) }).await;
                    } else {
                        let wire = turn.wire_id("steer");
                        write(&mut writer, delivery.message.wire("steer", &wire)).await?;
                        turn.steer = Some(Steering { wire, id: delivery.id, deadline: Some(Instant::now() + RPC_TIMEOUT) });
                    }
                }
                Some(PiAction::Compact { id, instructions, since }) => {
                    if turn.busy() {
                        let _ = report(PiEvent::Busy).await;
                        let _ = report(PiEvent::CompactDeferred(id)).await;
                    } else if context.compacted_since(since) {
                        let _ = report(PiEvent::CompactFinished { id, result: Ok(()) }).await;
                        let _ = report(PiEvent::Ready).await;
                    } else {
                        let wire = turn.wire_id("compact");
                        let mut command = json!({"type":"compact", "id":wire});
                        if !instructions.is_empty() { command["customInstructions"] = json!(instructions); }
                        turn.compact = Some(ManualCompact { wire, id, end: None });
                        turn.expect("compact");
                        write(&mut writer, command).await?;
                    }
                }
                Some(action @ (PiAction::Deliver(_) | PiAction::CompactCheck { .. } | PiAction::Send(_) | PiAction::Close | PiAction::Quit | PiAction::SetModel(_))) => {
                    if turn.busy() {
                        let _ = report(PiEvent::Busy).await;
                        let reason = match &action {
                            PiAction::SetModel(_) => "Pi is still working; model unchanged",
                            PiAction::Close | PiAction::Quit => "Pi is still working; session kept open",
                            _ => "Pi is still working",
                        };
                        let _ = report(delivery_refused(action, reason.into(), true)).await;
                    } else {
                        turn.preflight(&mut writer, action).await?;
                    }
                }
                Some(PiAction::Abort) if turn.abort_pending.is_none() && turn.active() => {
                    let wire = turn.wire_id("abort");
                    turn.abort_pending = Some(wire.clone());
                    if let Some((sequence, response)) = turn.dialog.cancel() {
                        write(&mut writer, response).await?;
                        turn.resume_command_timeout();
                        let _ = report(PiEvent::QuestionClosed { sequence, timed_out: false }).await;
                    }
                    request(&mut writer, "abort", &wire).await?;
                }
                Some(PiAction::Abort) if !turn.active() => {
                    let _ = report(PiEvent::Notice("No active Pi operation to abort".into())).await;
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
                    Record::Oversized(kind) => match kind {
                        Oversized::History if turn.completed("history") => {
                            transcript.omit_history();
                            turn.expect("state");
                            request(&mut writer, "get_state", "state").await?;
                        }
                        Oversized::Models if turn.completed("models") => {
                            let _ = report(PiEvent::Models(Err("Pi’s model list exceeds Den’s RPC limit".into()))).await;
                        }
                        Oversized::Commands(sequence) => {
                            if commands_pending.take_if(|(request, _, _)| *request == sequence).is_some() {
                                let _ = report(PiEvent::Commands { request: sequence, result: Err("Pi’s command list exceeds Den’s RPC limit".into()) }).await;
                            }
                        }
                        Oversized::HistoryLeaf(wire) => {
                            if let Some(query) = leaf_query.take_if(|query| query.wire == wire) {
                                let _ = report(query.finish(Err("Pi history reply exceeds Den’s RPC limit".into()))).await;
                            }
                        }
                        _ => transcript.omit_event(),
                    }
                    Record::Message(message) => {
                        let now = Instant::now();
                        metrics.observe(&message, now);
                        if context.observe(&message) {
                            let _ = report(PiEvent::ContextCompacted { estimated: context.estimated, window: context.model_window, automatic: context.automatic }).await;
                        }
                        match message["type"].as_str() {
                            Some("response") => {
                                let success = message["success"] == true;
                                let error = || message["error"].as_str().map_or_else(|| "Pi request failed".into(), brief);
                                match message["id"].as_str() {
                                    Some(id) if leaf_query.as_ref().is_some_and(|query| query.wire == id) => {
                                        if let Some(query) = leaf_query.take() {
                                            let _ = report(query.response(&message, now)).await;
                                        }
                                    }
                                    Some("history") if turn.completed("history") => {
                                        if !success { return Err(io::Error::other(error())); }
                                        transcript.load(&message["data"]["messages"])?;
                                        turn.expect("state");
                                        request(&mut writer, "get_state", "state").await?;
                                    }
                                    Some(id) if (id == "state" && turn.completed("state"))
                                        || (turn.preflight.as_ref().is_some_and(|(wire, _)| id == wire) && turn.completed("preflight")) => {
                                        let action = turn.preflight.take().map(|(_, action)| action);
                                        let data = &message["data"];
                                        if !success || !data.is_object() {
                                            let reason = if success { "Pi returned invalid idle state".into() } else { error() };
                                            if let Some(action) = action {
                                                let busy = turn.busy();
                                                if busy { let _ = report(PiEvent::Busy).await; }
                                                let handoff = matches!(action, PiAction::Close | PiAction::Quit | PiAction::Switch(_) | PiAction::Control(PiControl::New));
                                                let _ = report(delivery_refused(action, reason, busy && handoff)).await;
                                                if !busy { let _ = report(PiEvent::Ready).await; }
                                                continue;
                                            }
                                            return Err(io::Error::other(reason));
                                        }
                                        let state = ProbeState::parse(data);
                                        turn.running |= state.streaming;
                                        turn.compacting |= state.compacting;
                                        if let Some(count) = state.pending_messages { turn.remote_pending = count > 0; }
                                        let next_model = PiModel::parse(&data["model"]);
                                        context.model_window = data["model"]["contextWindow"].as_u64().filter(|&window| window > 0);
                                        if id == "state" { refresh_stats = true; }
                                        if let Some(path) = saved_session_file(data) {
                                            if session_file.as_ref() != Some(&path) {
                                                if let Some(directory) = session_directory::read(path.clone()).await {
                                                    let _ = report(PiEvent::SessionWorkingDirectory(directory)).await;
                                                }
                                                let _ = report(PiEvent::SessionFile(path.clone())).await;
                                            }
                                            session_file = Some(path);
                                        }
                                        let _ = report(PiEvent::SessionInfo {
                                            id: data["sessionId"].as_str().filter(|id| !id.is_empty()).map(brief),
                                            name: data["sessionName"].as_str().map(brief),
                                            thinking: thinking(&data["model"], &data["thinkingLevel"]),
                                        }).await;
                                        if model != next_model {
                                            model = next_model;
                                            let _ = report(PiEvent::Model(model.clone())).await;
                                        }
                                        // A probe can discover activity, but only settlement can clear a known run.
                                        if turn.busy() {
                                            let _ = report(PiEvent::Busy).await;
                                            if let Some(action) = action {
                                                let reason = match action {
                                                    PiAction::SetModel(_) => "Pi is still working; model unchanged",
                                                    PiAction::Close | PiAction::Quit | PiAction::Switch(_) => "Pi is still working; session kept open",
                                                    _ => "Pi is still working",
                                                };
                                                let _ = report(delivery_refused(action, reason.into(), true)).await;
                                            }
                                        } else {
                                            match action {
                                                Some(PiAction::CompactCheck { id, since }) => {
                                                    let result = if verified_idle(data) { Ok(context.compacted_since(since)) }
                                                        else { Err("Pi did not confirm idle state and an empty RPC queue".into()) };
                                                    let _ = report(PiEvent::CompactChecked { id, result }).await;
                                                }
                                                Some(PiAction::Deliver(delivery)) => {
                                                    if let Err(reason) = delivery.message.validate_model(model.as_ref()) {
                                                        let _ = report(PiEvent::Delivered { id: delivery.id, result: Err(reason.into()) }).await;
                                                    } else {
                                                        turn.prompt(&mut writer, delivery.message.wire("prompt", ""), Some(delivery.id)).await?;
                                                    }
                                                }
                                                Some(PiAction::Send(text)) => {
                                                    turn.prompt(&mut writer, json!({"type":"prompt","message":text}), None).await?;
                                                }
                                                Some(PiAction::Close | PiAction::Quit) => closing = true,
                                                Some(PiAction::Switch(target)) => {
                                                    closing = true;
                                                    switch = Some(target);
                                                }
                                                Some(PiAction::Control(control)) => {
                                                    let stale = matches!(&control, PiControl::SetThinking { model: expected, .. } if expected != &model);
                                                    if !verified_idle(data) || stale {
                                                        let error = if stale { "the model changed; reopen the thinking picker" }
                                                            else { "Pi did not confirm idle state and an empty RPC queue" };
                                                        let _ = report(controls::failure(control, error, false)).await;
                                                    } else {
                                                        let wire = turn.wire_id(control.command());
                                                        write(&mut writer, control.wire(&wire)).await?;
                                                        pending_control = Some((wire, control, thinking_level(&data["thinkingLevel"])));
                                                        turn.expect("control");
                                                    }
                                                }
                                                Some(PiAction::Name(name)) => {
                                                    if verified_idle(data) {
                                                        turn.expect("set_session_name");
                                                        write(&mut writer, json!({"type":"set_session_name","id":"set_session_name","name":name})).await?;
                                                    } else {
                                                        let _ = report(PiEvent::Notice("Pi did not confirm idle state; session name unchanged".into())).await;
                                                    }
                                                }
                                                Some(PiAction::SetModel(choice)) => {
                                                    if verified_idle(data) {
                                                        turn.expect("set_model");
                                                        write(&mut writer, json!({"type":"set_model","id":"set_model","provider":choice.provider,"modelId":choice.id})).await?;
                                                    } else {
                                                        let _ = report(PiEvent::Notice("Pi did not confirm idle state; model unchanged".into())).await;
                                                    }
                                                }
                                                _ => {},
                                            }
                                        }
                                    }
                                    Some(id) if message["command"] == "get_commands"
                                        && commands_pending.as_ref().is_some_and(|(_, wire, _)| wire == id) => {
                                        if let Some((request, _, deadline)) = commands_pending.take() {
                                            let result = if now >= deadline {
                                                Err("Pi did not answer command discovery in time".into())
                                            } else if success {
                                                commands::available_commands(&message["data"]["commands"])
                                            } else { Err(error()) };
                                            let _ = report(PiEvent::Commands { request, result }).await;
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
                                            if success {
                                                let mut stats = PiSessionStats::parse(&message["data"]);
                                                if stats.context.is_some_and(|(tokens, _)| tokens.is_some()) {
                                                    context.awaiting_usage = false;
                                                } else if context.awaiting_usage {
                                                    stats.set_compaction_context(context.estimated, context.model_window);
                                                }
                                                let _ = report(PiEvent::SessionStats(Some(stats))).await;
                                            } else if !context.awaiting_usage {
                                                let _ = report(PiEvent::SessionStats(None)).await;
                                            }
                                        }
                                    }
                                    Some("models") if turn.completed("models") => {
                                        let result = if success {
                                            available_models(&message["data"]["models"]).map(|models| (models, model.clone()))
                                        } else { Err(error()) };
                                        let _ = report(PiEvent::Models(result)).await;
                                    }
                                    Some(id) if pending_control.as_ref().is_some_and(|(wire, _, _)| id == wire) && turn.completed("control") => {
                                        if let Some((_, control, current)) = pending_control.take() {
                                            let busy = turn.active() || turn.remote_pending;
                                            if !success {
                                                let _ = report(controls::failure(control, &error(), busy)).await;
                                            } else {
                                                match control.finish(&message["data"], current, busy) {
                                                    ControlReply::Fresh => {
                                                        let previous_file = match session_file.take() {
                                                            Some(path) if tokio::time::timeout(Duration::from_secs(1), tokio::fs::metadata(&path)).await
                                                                .is_ok_and(|result| result.is_ok_and(|metadata| metadata.is_file())) => Some(path),
                                                            _ => None,
                                                        };
                                                        let _ = report(PiEvent::FreshSession { previous_file }).await;
                                                        transcript = Transcript::default();
                                                        metrics = TurnMetrics::default();
                                                        context = ContextAfterCompaction::default();
                                                        model = None;
                                                        stats_pending = None;
                                                        (saved_tx, saved_rx) = mpsc::channel(1);
                                                        saved_pending = false;
                                                        refresh_saved = true;
                                                        // Reload native state before accepting any action in the new conversation.
                                                        turn.expect("history");
                                                        request(&mut writer, "get_messages", "history").await?;
                                                    }
                                                    ControlReply::Uncertain => return Err(io::Error::other("Pi returned an invalid new-session acknowledgment; drafts kept")),
                                                    ControlReply::Report { event, refresh_state } => {
                                                        let _ = report(event).await;
                                                        if refresh_state {
                                                            turn.expect("state");
                                                            request(&mut writer, "get_state", "state").await?;
                                                        }
                                                    }
                                                }
                                            }
                                        }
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
                                            let label = PiModel::parse(&message["data"]).map_or_else(|| "Pi model changed".into(), |model| format!("Pi model: {}", model.label()));
                                            let _ = report(PiEvent::Notice(label)).await;
                                            turn.expect("state");
                                            request(&mut writer, "get_state", "state").await?;
                                        } else {
                                            let _ = report(PiEvent::Notice(format!("Cannot change Pi model: {}", error()))).await;
                                        }
                                    }
                                    Some(id) if turn.prompt.as_ref().is_some_and(|(wire, _)| id == wire) && turn.completed("prompt") => {
                                        let delivery = turn.prompt.take().and_then(|(_, id)| id);
                                        let result = if success {
                                            match message["data"]["disposition"].as_str() {
                                                Some("started" | "queued") => {
                                                    if !turn.settled_before_ack {
                                                        turn.running = true;
                                                        context.compacted_last = false;
                                                    }
                                                }
                                                Some("handled") => {
                                                    let _ = report(PiEvent::Feedback {
                                                        level: PiNoticeLevel::Info,
                                                        message: "Handled by Pi (no agent turn)".into(),
                                                    }).await;
                                                    turn.expect("state");
                                                    request(&mut writer, "get_state", "state").await?;
                                                }
                                                _ => return Err(io::Error::other("Unknown Pi prompt disposition; delivery is uncertain")),
                                            }
                                            Ok(())
                                        } else { Err(error()) };
                                        let event = match (delivery, result) {
                                            (Some(id), result) => PiEvent::Delivered { id, result },
                                            (None, Ok(())) => PiEvent::Accepted,
                                            (None, Err(error)) => PiEvent::Rejected(error),
                                        };
                                        let _ = report(event).await;
                                    }
                                    Some(id) if turn.steer.as_ref().is_some_and(|steer| id == steer.wire) => {
                                        if let Some(steer) = turn.steer.take() {
                                            let result = if !success { Err(error()) }
                                                else if matches!(message["data"]["disposition"].as_str(), Some("queued" | "handled")) { Ok(()) }
                                                else { Err("Pi did not confirm the steer disposition; delivery is uncertain".into()) };
                                            let _ = report(PiEvent::Delivered { id: steer.id, result }).await;
                                        }
                                    }
                                    Some(id) if turn.compact.as_ref().is_some_and(|compact| id == compact.wire) && turn.completed("compact") => {
                                        if let Some(compact) = turn.compact.take() {
                                            let result = compaction::resolve(compact.end.as_ref(), &message);
                                            if let Err(reason) = &result {
                                                transcript.compaction_failed(reason);
                                            } else if compact.end.is_none() {
                                                let event = json!({"type":"compaction_end","reason":"manual","result":message["data"]});
                                                transcript.observe(&event);
                                                context.observe(&event);
                                                let _ = report(PiEvent::ContextCompacted { estimated: context.estimated, window: context.model_window, automatic: context.automatic }).await;
                                            }
                                            turn.compacting = false;
                                            if !turn.running { turn.abort_pending = None; }
                                            let _ = report(PiEvent::CompactFinished { id: compact.id, result: result.map_err(|reason| reason.chars().take(500).map(|ch| if ch.is_control() { ' ' } else { ch }).collect()) }).await;
                                            refresh_stats = true;
                                            refresh_saved = true;
                                        }
                                    }
                                    Some(id) if turn.abort_pending.as_deref() == Some(id) => {
                                        turn.abort_pending = None;
                                        if !success { let _ = report(PiEvent::Notice(error())).await; }
                                    }
                                    _ => {}
                                }
                            }
                            Some("agent_start") => turn.running = true,
                            Some("agent_settled") => {
                                turn.running = false;
                                turn.abort_pending = None;
                                turn.settled_before_ack = true;
                                transcript.settled();
                                if let Some((at, stats)) = metrics.finish(now, std::time::SystemTime::now()) {
                                    transcript.turn_stats(at, stats);
                                }
                                refresh_stats = true;
                                refresh_saved = true;
                            }
                            Some("queue_update") => {
                                if let Some((steering, follow_up)) = remote_queue(&message) {
                                    turn.remote_pending = !steering.is_empty() || !follow_up.is_empty();
                                    let _ = report(PiEvent::Queue { steering, follow_up }).await;
                                }
                            }
                            Some("compaction_start") => turn.compacting = true,
                            Some("compaction_end") => {
                                turn.compacting = false;
                                refresh_stats = true;
                                let end = compaction::End::parse(&message);
                                if end.reason().is_none() {
                                    transcript.observe(&message);
                                }
                                if let Some(compact) = &mut turn.compact && message["reason"] == "manual" {
                                    // The matching RPC response is the only feedback path for this attempt.
                                    compact.end = Some(end);
                                } else {
                                    let (level, message) = if let Some(reason) = end.reason() {
                                        transcript.compaction_failed(reason);
                                        (PiNoticeLevel::Warning, format!("Compaction: {}", brief(reason)))
                                    } else {
                                        (PiNoticeLevel::Info, "Pi compacted the conversation".into())
                                    };
                                    let _ = report(PiEvent::Feedback { level, message }).await;
                                }
                            }
                            Some("message_start" | "message_end" | "message_update" | "tool_execution_start" | "tool_execution_update" | "tool_execution_end") => {
                                if let Some(error) = transcript.observe(&message) {
                                    let _ = report(PiEvent::Notice(error)).await;
                                }
                            }
                            Some("extension_ui_request") => match ExtensionEvent::parse(&message, now) {
                                Some(ExtensionEvent::Feedback(event)) => { let _ = report(event).await; }
                                Some(ExtensionEvent::Ask { id, .. } | ExtensionEvent::Reject { id, .. }) if turn.dialog.has_id(&id) => {},
                                Some(ExtensionEvent::Ask { id, .. }) if turn.dialog.active() => {
                                    write(&mut writer, interaction::cancelled(&id)).await?;
                                    let _ = report(PiEvent::Feedback {
                                        level: PiNoticeLevel::Warning,
                                        message: "Canceled an overlapping Pi question (one at a time)".into(),
                                    }).await;
                                }
                                Some(ExtensionEvent::Reject { id, reason }) => {
                                    write(&mut writer, interaction::cancelled(&id)).await?;
                                    let _ = report(PiEvent::Feedback { level: PiNoticeLevel::Warning, message: reason.into() }).await;
                                }
                                Some(ExtensionEvent::Ask { id, kind, title, deadline }) => {
                                    let question = turn.dialog.open(id, title, kind, deadline);
                                    let _ = report(PiEvent::Question(question)).await;
                                }
                                None => {},
                            },
                            Some("auto_retry_start" | "auto_retry_end") => {
                                if let Some(event) = interaction::retry(&message) {
                                    let _ = report(event).await;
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
            } else if turn.active() || turn.remote_pending {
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
    (model["reasoning"] == true)
        .then(|| thinking_level(value))
        .flatten()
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
        "compact" => "Still waiting for Pi to acknowledge compaction; nothing was retried",
        "models" | "set_model" => "Still waiting for Pi to answer the model request",
        "set_session_name" => "Still waiting for Pi to acknowledge the session name",
        "control" => "Still waiting for Pi to answer the control request; nothing was retried",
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

enum Oversized {
    History,
    HistoryLeaf(String),
    Models,
    Commands(u64),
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
                    } else if let Some(wire) = LeafQuery::wire_in_header(prefix) {
                        Oversized::HistoryLeaf(wire.to_owned())
                    } else if let Some(request) = commands::oversized_request(prefix) {
                        Oversized::Commands(request)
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
