//! Nest's local daemon protocol. No daemon lifecycle or credential access.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

use crate::document::{Document, rendered_markdown::render_nest};

mod cache;

const RESPONSE_LIMIT: usize = 2 * 1024 * 1024;
const TRANSCRIPT_LIMIT: usize = 480 * 1024;
pub(super) const MAX_DRAFT_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Connection {
    socket: PathBuf,
    identity: String,
}

pub(super) enum Operation {
    Sessions,
    Choices {
        id: u64,
        fork: bool,
        before: Option<u64>,
    },
    Fork {
        id: u64,
        request: String,
        point: ForkPoint,
        action: ForkAction,
    },
    Create {
        checkout: PathBuf,
        request: String,
    },
    View {
        id: u64,
        prompts: Vec<TrackedPrompt>,
    },
    Withdraw {
        id: u64,
        request: String,
    },
    Send {
        id: u64,
        request: String,
        text: String,
        mode: PromptMode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ForkPoint {
    Tip,
    Start,
    Entry(u64),
}

impl ForkPoint {
    fn wire(self) -> String {
        match self {
            Self::Tip => "tip".into(),
            Self::Start => "start".into(),
            Self::Entry(entry) => entry.to_string(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ForkAction {
    Create,
    Check,
    Retry,
    Cancel,
}

#[derive(Clone, Copy)]
pub(super) enum ChoiceValue {
    Branch(u64),
    Fork(ForkPoint),
    Older(u64),
}

pub(super) struct NestChoice {
    pub label: String,
    pub detail: String,
    pub value: ChoiceValue,
    pub current: bool,
    pub preview: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub(super) enum ForkReceipt {
    Queued,
    Forked { branch: u64, at: u64 },
    Cancelled { reason: String },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptMode {
    FollowUp,
    Steer,
}

impl PromptMode {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::FollowUp => "Follow-up",
            Self::Steer => "Steer",
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::FollowUp => "input",
            Self::Steer => "steer",
        }
    }
}

#[derive(Clone)]
pub(super) struct TrackedPrompt {
    pub number: u64,
    pub request: String,
    pub text: String,
    pub mode: PromptMode,
    pub state: PromptState,
    pub entry: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptState {
    Checking,
    Queued,
    Placed,
    Recoverable,
}

#[derive(Deserialize)]
pub(super) struct PromptReceipt {
    state: String,
    entry: Option<u64>,
}

impl PromptReceipt {
    pub(super) fn withdrawn(&self) -> bool {
        self.state == "stopped" && self.entry.is_none()
    }

    pub(super) fn apply(self, prompt: &mut TrackedPrompt) {
        prompt.entry = self.entry.or(prompt.entry);
        prompt.state = if prompt.state == PromptState::Placed
            || prompt.entry.is_some()
            || matches!(self.state.as_str(), "running" | "answered")
        {
            PromptState::Placed
        } else {
            match self.state.as_str() {
                "queued" => PromptState::Queued,
                "stopped" | "failed" | "not-run" => PromptState::Recoverable,
                _ => PromptState::Checking,
            }
        };
    }
}

pub struct NestRequest {
    pub(super) serial: u64,
    pub(super) connection: Option<Connection>,
    pub(super) operation: Operation,
}

pub struct NestReply {
    pub(super) serial: u64,
    pub(super) connection: Option<Connection>,
    pub(super) result: Result<Outcome, String>,
}

pub(super) enum Outcome {
    Sessions(Vec<NestChoice>),
    Choices(Vec<NestChoice>),
    Fork(ForkReceipt, Option<Box<Outcome>>),
    Transcript {
        id: u64,
        document: Box<Document>,
        busy: bool,
        prompts: Vec<TrackedPrompt>,
        identity: String,
    },
    Sent,
    Withdrawn(PromptReceipt),
}

impl NestRequest {
    pub async fn run(self) -> NestReply {
        let mut connection = self.connection;
        let result = async {
            if connection.is_none() {
                connection = Some(Connection::connect().await?);
            }
            let connection = connection.as_ref().ok_or("Nest unavailable")?;
            match self.operation {
                Operation::Sessions => connection.sessions().await,
                Operation::Choices { id, fork, before } => {
                    connection.choices(id, fork, before).await
                }
                Operation::Fork {
                    id,
                    request,
                    point,
                    action,
                } => {
                    let receipt = connection.fork(id, &request, point, action).await?;
                    if let ForkReceipt::Forked { branch, at } = receipt
                        && (branch == id || matches!(point, ForkPoint::Entry(entry) if entry != at))
                    {
                        return Err(
                            "Nest fork receipt does not match the requested boundary".into()
                        );
                    }
                    let attach = match receipt {
                        ForkReceipt::Forked { branch, .. } if action == ForkAction::Create => {
                            connection
                                .transcript(branch, Vec::new())
                                .await
                                .ok()
                                .map(Box::new)
                        }
                        _ => None,
                    };
                    Ok(Outcome::Fork(receipt, attach))
                }
                Operation::View { id, prompts } => connection.transcript(id, prompts).await,
                Operation::Withdraw { id, request } => connection
                    .prompt_receipt(id, &request, true)
                    .await
                    .map(Outcome::Withdrawn),
                Operation::Create { checkout, request } => {
                    let checkout = checkout
                        .to_str()
                        .ok_or("Nest requires a UTF-8 checkout path")?;
                    let query: String = url::form_urlencoded::Serializer::new(String::new())
                        .append_pair("checkout", checkout)
                        .append_pair("requestId", &request)
                        .finish();
                    let created: Conversation = connection
                        .read(&format!("/project/chats?{query}"), Some(b"{}"))
                        .await?;
                    connection.transcript(created.id, Vec::new()).await
                }
                Operation::Send {
                    id,
                    request,
                    text,
                    mode,
                } => {
                    let body = serde_json::to_vec(
                        &serde_json::json!({"requestId": request, "text": text}),
                    )
                    .map_err(|_| "Cannot encode Nest prompt")?;
                    let _: serde_json::Value = connection
                        .read(&format!("/chats/{id}/{}", mode.endpoint()), Some(&body))
                        .await?;
                    Ok(Outcome::Sent)
                }
            }
        }
        .await;
        NestReply {
            serial: self.serial,
            connection,
            result,
        }
    }
}

impl Connection {
    async fn connect() -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Identity {
            identity: String,
        }
        let socket = socket_path()?;
        let Identity { identity } = exchange(&socket, "/identity", None).await?;
        if identity.is_empty()
            || identity.len() > 128
            || !identity
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err("Invalid Nest installation identity".into());
        }
        Ok(Self { socket, identity })
    }

    async fn read<T: serde::de::DeserializeOwned>(
        &self,
        route: &str,
        body: Option<&[u8]>,
    ) -> Result<T, String> {
        exchange(
            &self.socket,
            &format!("/installations/{}{route}", self.identity),
            body,
        )
        .await
    }

    async fn choices(&self, id: u64, fork: bool, before: Option<u64>) -> Result<Outcome, String> {
        if !fork {
            let tree: SessionTree = self.read(&format!("/chats/{id}/tree"), None).await?;
            if tree.root != id && !tree.branches.iter().any(|branch| branch.id == id) {
                return Err("The attached conversation is not a root or a fork".into());
            }
            return Ok(Outcome::Choices(tree.choices(id)));
        }
        if let Some(before) = before {
            let history: History = self
                .read(&format!("/chats/{id}/history?before={before}"), None)
                .await?;
            return Ok(Outcome::Choices(turn_choices(
                &history.entries,
                &history.turns,
                history.before.filter(|&next| next != before),
            )));
        }
        let tree_route = format!("/chats/{id}/tree");
        let view_route = format!("/chats/{id}/view");
        let (tree, view) = tokio::try_join!(
            self.read::<SessionTree>(&tree_route, None),
            self.read::<View>(&view_route, None),
        )?;
        if view.conversation.id != id
            || (tree.root != id && !tree.branches.iter().any(|branch| branch.id == id))
        {
            return Err("Forking needs an attached root or branch".into());
        }
        let mut choices = vec![NestChoice {
            label: if view.progress.busy {
                "Current tip · after the running turn succeeds"
            } else {
                "Current tip"
            }
            .into(),
            detail: "Same checkout · does not copy files".into(),
            value: ChoiceValue::Fork(ForkPoint::Tip),
            current: false,
            preview: None,
        }];
        if tree.start.is_some() {
            choices.push(NestChoice {
                label: "Session start".into(),
                detail: "No prior turns · same checkout".into(),
                value: ChoiceValue::Fork(ForkPoint::Start),
                current: false,
                preview: None,
            });
        }
        choices.extend(turn_choices(&view.entries, &view.turns, view.before));
        Ok(Outcome::Choices(choices))
    }

    async fn fork(
        &self,
        id: u64,
        request: &str,
        point: ForkPoint,
        action: ForkAction,
    ) -> Result<ForkReceipt, String> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("requestId", request)
            .finish();
        let lookup = format!("/chats/{id}/fork?{query}");
        match action {
            ForkAction::Check => return self.read(&lookup, None).await,
            ForkAction::Cancel => {
                return self
                    .read(&format!("/chats/{id}/cancel-fork?{query}"), Some(b""))
                    .await;
            }
            ForkAction::Retry => match self.read(&lookup, None).await {
                Err(error) if error == "Nest returned HTTP 404" => {}
                result => return result,
            },
            ForkAction::Create => {}
        }
        self.read(&format!("{lookup}&point={}", point.wire()), Some(b""))
            .await
    }

    async fn sessions(&self) -> Result<Outcome, String> {
        #[derive(Deserialize)]
        struct Catalog {
            sessions: Vec<Session>,
        }
        #[derive(Deserialize)]
        struct Session {
            id: u64,
            title: Option<String>,
            checkout: Option<String>,
        }
        let catalog: Catalog = self.read("/sessions", None).await?;
        Ok(Outcome::Sessions(
            catalog
                .sessions
                .into_iter()
                .map(|session| {
                    let title = session
                        .title
                        .as_deref()
                        .map(short_line)
                        .filter(|title| !title.is_empty())
                        .unwrap_or_else(|| "Untitled".into());
                    let checkout = session.checkout.unwrap_or_else(|| "Home".into());
                    NestChoice {
                        label: format!("#{} · {title}", session.id),
                        detail: checkout.clone(),
                        value: ChoiceValue::Branch(session.id),
                        current: false,
                        preview: Some(format!(
                            "Nest session #{}\n{title}\n\nCheckout: {checkout}",
                            session.id
                        )),
                    }
                })
                .collect(),
        ))
    }

    async fn prompt_receipt(
        &self,
        id: u64,
        request: &str,
        withdraw: bool,
    ) -> Result<PromptReceipt, String> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("requestId", request)
            .finish();
        let (endpoint, body) = if withdraw {
            ("withdraw-prompt", Some(&b""[..]))
        } else {
            ("prompt", None)
        };
        self.read(&format!("/chats/{id}/{endpoint}?{query}"), body)
            .await
    }

    async fn transcript(
        &self,
        id: u64,
        mut prompts: Vec<TrackedPrompt>,
    ) -> Result<Outcome, String> {
        let mut receipts = tokio::task::JoinSet::new();
        for (index, prompt) in prompts.iter().enumerate().filter(|(_, prompt)| {
            matches!(prompt.state, PromptState::Checking | PromptState::Queued)
                || (prompt.state == PromptState::Placed && prompt.entry.is_none())
        }) {
            let connection = self.clone();
            let request = prompt.request.clone();
            receipts.spawn(
                async move { (index, connection.prompt_receipt(id, &request, false).await) },
            );
        }
        let view_route = format!("/chats/{id}/view");
        let tree_route = format!("/chats/{id}/tree");
        let transcript = async {
            let view: View = self.read(&view_route, None).await?;
            if view.conversation.id != id {
                return Err("Nest returned a different conversation".to_owned());
            }
            let warnings = self.cache_warnings(&view).await;
            Ok((view, warnings))
        };
        let (transcript, tree) =
            tokio::join!(transcript, self.read::<SessionTree>(&tree_route, None));
        let (view, warnings) = transcript?;
        while let Some(result) = receipts.join_next().await {
            if let Ok((index, receipt)) = result {
                match receipt {
                    Ok(receipt) => receipt.apply(&mut prompts[index]),
                    Err(_) if prompts[index].state == PromptState::Queued => {
                        prompts[index].state = PromptState::Checking
                    }
                    Err(_) => {}
                }
            }
        }
        let tree = tree.ok();
        let identity = tree
            .as_ref()
            .map_or_else(|| format!("#{id}"), |tree| tree.identity(id));
        let mut sections = view.markdown_sections(&prompts, &warnings);
        if let Some(tree) = tree {
            sections[0] = format!(
                "# Nest · {}\n\n{}\n\n{}",
                literal(&identity),
                tree.context(id),
                sections[0].split_once("\n\n").map_or("", |(_, body)| body)
            );
        }
        let document =
            render_nest(sections.iter().map(String::as_str)).map_err(|error| error.to_string())?;
        Ok(Outcome::Transcript {
            id,
            document: Box::new(document),
            busy: view.progress.busy,
            prompts,
            identity,
        })
    }
}

fn socket_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("DEN_NEST_SOCKET") {
        return absolute_socket(PathBuf::from(path));
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let state = state
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))
        .ok_or("Set DEN_NEST_SOCKET to Nest's absolute socket path")?;
    absolute_socket(state.join("nest/nest.sock"))
}

fn absolute_socket(path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("Nest socket path must be absolute".into())
    }
}

async fn exchange<T: serde::de::DeserializeOwned>(
    socket: &Path,
    route: &str,
    body: Option<&[u8]>,
) -> Result<T, String> {
    let uri = format!("http://localhost{route}");
    let mut args: Vec<&OsStr> = [
        "-q",
        "--silent",
        "--noproxy",
        "*",
        "--globoff",
        "--max-time",
        "3",
        "--proto",
        "=http",
        "--unix-socket",
    ]
    .into_iter()
    .map(OsStr::new)
    .collect();
    args.push(socket.as_os_str());
    args.extend(["--write-out", "\n%{http_code}"].map(OsStr::new));
    if body.is_some() {
        args.extend(
            [
                "--header",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
            ]
            .map(OsStr::new),
        );
    }
    args.extend([OsStr::new("--"), OsStr::new(&uri)]);
    let output = tokio::time::timeout(
        Duration::from_secs(4),
        super::subprocess::run("curl", &args, Path::new("/"), body, RESPONSE_LIMIT),
    )
    .await
    .map_err(|_| "Nest request timed out")??;
    if !output.status.success() {
        return Err("Nest socket unavailable or request timed out".into());
    }
    let split = output
        .stdout
        .iter()
        .rposition(|&b| b == b'\n')
        .ok_or("Invalid Nest HTTP response")?;
    let (json, status) = output.stdout.split_at(split);
    let code = std::str::from_utf8(&status[1..])
        .ok()
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("Invalid Nest HTTP status")?;
    if !(200..300).contains(&code) {
        return Err(format!("Nest returned HTTP {code}"));
    }
    serde_json::from_slice(json).map_err(|_| "Invalid Nest response".into())
}

#[derive(Deserialize)]
struct SessionTree {
    root: u64,
    start: Option<u64>,
    title: Option<String>,
    branches: Vec<BranchLink>,
}

#[derive(Deserialize)]
struct BranchLink {
    id: u64,
    parent: u64,
    at: u64,
    title: Option<String>,
}

impl BranchLink {
    fn identity(&self) -> String {
        let title = self
            .title
            .as_deref()
            .map(short_line)
            .filter(|title| !title.is_empty());
        format!("#{} {}", self.id, title.as_deref().unwrap_or("Branch"))
    }
}

impl SessionTree {
    fn identity(&self, id: u64) -> String {
        if id == self.root {
            format!("#{id} Root")
        } else if let Some(branch) = self.branches.iter().find(|b| b.id == id) {
            branch.identity()
        } else {
            format!("#{id}")
        }
    }

    fn context(&self, id: u64) -> String {
        let session = self
            .title
            .as_deref()
            .map(short_line)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| format!("Session #{}", self.root));
        let parent = self
            .branches
            .iter()
            .find(|b| b.id == id)
            .map_or_else(String::new, |b| {
                format!(" · from #{} at entry {} · same checkout", b.parent, b.at)
            });
        format!(
            "{}{parent} · `:nestbranches` switches · `:nestfork` forks",
            literal(&session)
        )
    }

    fn choices(&self, active: u64) -> Vec<NestChoice> {
        let mut choices = vec![NestChoice {
            label: self.identity(self.root),
            detail: self.title.as_deref().map(short_line).unwrap_or_default(),
            value: ChoiceValue::Branch(self.root),
            current: self.root == active,
            preview: Some(format!(
                "{}\n\nRoot of this session. Forks share its checkout.",
                self.identity(self.root)
            )),
        }];
        let mut children = std::collections::BTreeMap::<_, Vec<_>>::new();
        for branch in &self.branches {
            children.entry(branch.parent).or_default().push(branch);
        }
        let mut stack = vec![(self.root, 0usize, None::<&BranchLink>)];
        let mut seen = std::collections::BTreeSet::new();
        while let Some((id, depth, branch)) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            if let Some(branch) = branch {
                let identity = branch.identity();
                let detail = format!("From #{} at entry {}", branch.parent, branch.at);
                choices.push(NestChoice {
                    label: format!("{}{identity}", "  ".repeat(depth.min(6))),
                    preview: Some(format!(
                        "{identity}\n\n{detail}\nSession #{} · same checkout",
                        self.root
                    )),
                    detail,
                    value: ChoiceValue::Branch(id),
                    current: active == id,
                });
            }
            if let Some(branches) = children.get(&id) {
                stack.extend(
                    branches
                        .iter()
                        .rev()
                        .map(|&branch| (branch.id, depth + 1, Some(branch))),
                );
            }
        }
        choices
    }
}

fn short_line(value: &str) -> String {
    value
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(96)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[derive(Deserialize)]
struct History {
    entries: Vec<Entry>,
    before: Option<u64>,
    turns: Vec<Turn>,
}

fn turn_choices(entries: &[Entry], turns: &[Turn], before: Option<u64>) -> Vec<NestChoice> {
    let find = |id, role| {
        entries
            .iter()
            .find(|entry| entry.id == Some(id))
            .and_then(|entry| entry.model.iter().find(|message| message.role == role))
            .and_then(|message| message.content.first_text())
    };
    let mut latest: Vec<_> = turns.iter().collect();
    latest.sort_unstable_by_key(|turn| std::cmp::Reverse(turn.last));
    let mut choices: Vec<_> = latest
        .into_iter()
        .take(128)
        .map(|turn| {
            let prompt = find(turn.first, "user");
            let answer = find(turn.last, "assistant");
            let label = prompt
                .map(short_line)
                .filter(|text| !text.is_empty())
                .map_or_else(
                    || format!("Turn #{}", turn.last),
                    |text| format!("Turn #{} · {text}", turn.last),
                );
            let preview = match (prompt, answer) {
                (None, None) => None,
                (prompt, answer) => Some(format!(
                    "You\n{}\n\nNest\n{}",
                    prompt
                        .unwrap_or("Not on this page")
                        .chars()
                        .take(600)
                        .collect::<String>(),
                    answer
                        .unwrap_or("Not on this page")
                        .chars()
                        .take(1200)
                        .collect::<String>()
                )),
            };
            NestChoice {
                label,
                detail: format!("From branch #{} · same checkout", turn.conversation_id),
                value: ChoiceValue::Fork(ForkPoint::Entry(turn.last)),
                current: false,
                preview,
            }
        })
        .collect();
    if let Some(before) = before {
        choices.push(NestChoice {
            label: "Load older turns…".into(),
            detail: "Browse the preceding history page".into(),
            value: ChoiceValue::Older(before),
            current: false,
            preview: None,
        });
    }
    choices
}

#[derive(Deserialize)]
struct Turn {
    first: u64,
    last: u64,
    #[serde(rename = "conversationId")]
    conversation_id: u64,
}

#[derive(Deserialize)]
struct Conversation {
    id: u64,
}

#[derive(Deserialize)]
struct View {
    conversation: Conversation,
    entries: Vec<Entry>,
    before: Option<u64>,
    progress: Progress,
    #[serde(default)]
    turns: Vec<Turn>,
}

#[derive(Deserialize)]
struct Progress {
    busy: bool,
    phase: String,
    generation: Option<Generation>,
    #[serde(default)]
    tools: Vec<LiveTool>,
}

#[derive(Deserialize)]
struct LiveTool {
    name: String,
    status: String,
}

#[derive(Deserialize)]
struct Generation {
    text: String,
}

#[derive(Deserialize)]
struct Entry {
    id: Option<u64>,
    #[serde(rename = "conversationId")]
    conversation: Option<u64>,
    #[serde(default)]
    kind: String,
    model: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    role: String,
    content: Content,
    tool_name: Option<String>,
    is_error: Option<bool>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

impl Content {
    fn text_parts(&self) -> impl Iterator<Item = &str> {
        let (text, blocks) = match self {
            Self::Text(text) => (Some(text.as_str()), &[][..]),
            Self::Blocks(blocks) => (None, blocks.as_slice()),
        };
        text.into_iter()
            .chain(blocks.iter().filter_map(|block| block.text.as_deref()))
    }

    fn first_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Blocks(blocks) => blocks.iter().find_map(|block| block.text.as_deref()),
        }
    }
}

#[derive(Deserialize)]
struct Block {
    text: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
}

impl View {
    fn markdown_sections(
        &self,
        prompts: &[TrackedPrompt],
        warnings: &cache::Warnings,
    ) -> Vec<String> {
        let heading = format!(
            "# Nest · Conversation {}\n\nEnter opens the draft. `Ctrl-s` sends a follow-up; `Ctrl-g` steers. `G` jumps to the end, where queued prompts appear.\n\n",
            self.conversation.id
        );
        let mut tail = Vec::new();
        let mut remaining = TRANSCRIPT_LIMIT - heading.len();
        let mut trimmed = self.before.is_some();
        // Each warning is its own Markdown section, so an unfinished reply can't swallow it.
        'entries: for entry in self.entries.iter().rev() {
            for section in entry.model.iter().rev().flat_map(|message| {
                message
                    .markdown_sections(entry.id, prompts)
                    .into_iter()
                    .rev()
            }) {
                let Some(budget) = remaining.checked_sub(section.len() + 70) else {
                    trimmed = true;
                    break 'entries;
                };
                remaining = budget;
                tail.push(section);
            }
            if let Some(warning) = entry.id.and_then(|id| warnings.section(id)) {
                let Some(budget) = remaining.checked_sub(warning.len() + 70) else {
                    trimmed = true;
                    break;
                };
                remaining = budget;
                tail.push(warning);
            }
        }
        let mut sections = vec![heading];
        if trimmed {
            sections.push("*Only the newest messages are shown.*\n\n".into());
        }
        sections.extend(tail.into_iter().rev());
        // A generation snapshot is replaceable UI, never a committed message.
        if self.progress.busy
            && let Some(generation) = &self.progress.generation
            && !generation.text.is_empty()
        {
            let mut end = generation.text.len().min(64 * 1024);
            while !generation.text.is_char_boundary(end) {
                end -= 1;
            }
            let omitted = if end < generation.text.len() {
                "\n\n*Streaming reply truncated in Den.*"
            } else {
                ""
            };
            sections.push(format!(
                "## Nest · Streaming\n\n{}{omitted}\n\n",
                &generation.text[..end]
            ));
        }
        if self.progress.busy {
            sections.extend(self.progress.tools.iter().take(16).map(|tool| {
                let state = match tool.status.as_str() {
                    "running" => "running",
                    "queued" | "pending" => "pending",
                    "done" | "completed" => "finished",
                    "failed" | "error" => "error",
                    _ => "active",
                };
                super::tool_rows::label(&tool.name, state)
            }));
        }
        if let Some(queue) = queue_section(prompts) {
            sections.push(queue);
        }
        let status = match self.progress.phase.as_str() {
            "stopped" => Some("Nest stopped."),
            "failed" => Some("Nest turn failed."),
            _ if self.progress.busy => Some("Nest is working…"),
            _ => None,
        };
        if let Some(status) = status {
            sections.push(format!("\n*{status}*\n"));
        }
        sections
    }
}

impl Message {
    fn markdown_sections(&self, entry: Option<u64>, prompts: &[TrackedPrompt]) -> Vec<String> {
        use super::tool_rows;
        if self.role == "toolResult" {
            return vec![tool_rows::result(
                self.tool_name.as_deref().unwrap_or_default(),
                self.is_error,
                self.content.text_parts(),
                self.truncated,
            )];
        }
        let label = match self.role.as_str() {
            "assistant" => "Nest",
            "user" => {
                match entry.and_then(|id| prompts.iter().find(|prompt| prompt.entry == Some(id))) {
                    Some(prompt) if prompt.mode == PromptMode::Steer => "You · Steer",
                    Some(_) => "You · Follow-up",
                    None => "You",
                }
            }
            _ => return Vec::new(),
        };
        let mut sections = Vec::new();
        let body = self.content.text_parts().collect::<Vec<_>>().join("\n\n");
        if !body.is_empty() {
            sections.push(format!("## {label}\n\n{body}\n\n"));
        }
        if self.role == "assistant"
            && let Content::Blocks(blocks) = &self.content
        {
            let mut calls = blocks
                .iter()
                .filter(|block| block.kind.as_deref() == Some("toolCall"));
            sections.extend(
                calls
                    .by_ref()
                    .take(16)
                    .map(|tool| tool_rows::call(tool.name.as_deref().unwrap_or_default(), None)),
            );
            if calls.next().is_some() {
                sections.push("*Additional tool calls omitted in Den.*".into());
            }
        }
        sections
    }
}

fn queue_section(prompts: &[TrackedPrompt]) -> Option<String> {
    if prompts
        .iter()
        .all(|prompt| prompt.state == PromptState::Placed)
    {
        return None;
    }
    let mut queue = String::from(
        "## Your Nest queue\n\nUse `:nestedit N` to withdraw into the draft or `:nestcancel N` to cancel.\n\n",
    );
    for prompt in prompts
        .iter()
        .filter(|prompt| prompt.state != PromptState::Placed)
    {
        use std::fmt::Write as _;
        let state = match prompt.state {
            PromptState::Checking => "checking delivery",
            PromptState::Queued => "queued",
            PromptState::Recoverable => "not placed · recoverable",
            PromptState::Placed => continue,
        };
        let excerpt: String = prompt
            .text
            .trim()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect();
        let _ = writeln!(
            queue,
            "- **#{} {}** · {state} · {}",
            prompt.number,
            prompt.mode.label(),
            literal(&excerpt)
        );
    }
    Some(queue)
}

/// Session names and paths in the catalog are labels, not message content.
fn literal(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            escaped.push(' ');
            continue;
        }
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_snapshot_is_replaced_by_committed_reply() {
        let mut view: View = serde_json::from_value(serde_json::json!({
            "conversation": {"id": 7}, "entries": [],
            "progress": {"busy": true, "phase": "running", "generation": {"attempt": 1, "text": "First partial"}}
        })).unwrap();
        let render = |view: &View| {
            view.markdown_sections(&[], &cache::Warnings::default())
                .join("\n")
        };
        assert!(render(&view).contains("First partial"));
        view.progress.generation.as_mut().unwrap().text = "Retry partial".into();
        assert!(!render(&view).contains("First partial"));
        assert!(render(&view).contains("Retry partial"));
        view.progress.busy = false;
        view.entries = serde_json::from_value(
            serde_json::json!([{"model": [{"role": "assistant", "content": "Committed reply"}]}]),
        )
        .unwrap();
        let final_view = render(&view);
        assert!(!final_view.contains("Retry partial"));
        assert_eq!(final_view.matches("Committed reply").count(), 1);
    }

    #[test]
    fn transcript_renders_markdown_in_both_roles_and_isolates_unclosed_fences() {
        let view: View = serde_json::from_value(serde_json::json!({
            "conversation": {"id": 7}, "before": 2,
            "progress": {"busy": false, "phase": "idle"},
            "entries": [{"model": [
                {"role": "user", "content": "Explain **bold**\n\n- First\n- Second\n\n```text\nfrom prompt"},
                {"role": "assistant", "content": [{"type": "toolCall", "name": "internal"},
                    {"type": "text", "text": "This is **bold**.\n\n```text\nfrom code\n```"}]},
                {"role": "toolResult", "toolName": "internal", "isError": true, "content": [{"type": "text", "text": "tool output [literal](https://example.test)"}]}
            ]}]
        }))
        .unwrap();
        let sections = view.markdown_sections(&[], &cache::Warnings::default());
        let document = render_nest(sections.iter().map(String::as_str)).unwrap();
        let text = document.snapshot().to_string();
        assert!(document.is_nest());
        assert!(document.read_only_reason().is_some());
        assert!(text.contains("newest messages"));
        assert!(text.contains("Explain bold"));
        assert!(text.contains("First\n"));
        assert!(text.contains("Second\n"));
        let markdown = document.rendered_markdown().unwrap();
        assert_ne!(
            markdown.marks_at(text.find("Explain bold").unwrap() + "Explain ".len()),
            0
        );
        assert!(text.contains("from prompt"));
        assert!(text.contains("This is bold."));
        assert!(text.contains("from code"));
        assert!(!text.contains("```"));
        assert!(text.contains("Tool: internal · called"));
        assert!(text.contains("Tool: internal · error"));
        assert!(text.contains("tool output [literal](https://example.test)"));
    }
}
