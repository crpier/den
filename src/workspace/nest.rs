//! Nest's local daemon protocol. No daemon lifecycle or credential access.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

use crate::document::{Document, rendered_markdown::render_nest};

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
    Create {
        checkout: PathBuf,
        request: String,
    },
    Open(u64),
    Poll(u64),
    Send {
        id: u64,
        request: String,
        text: String,
    },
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
    Sessions(Document),
    Transcript {
        id: u64,
        document: Document,
        busy: bool,
    },
    Sent,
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
                Operation::Open(id) | Operation::Poll(id) => connection.transcript(id).await,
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
                    connection.transcript(created.id).await
                }
                Operation::Send { id, request, text } => {
                    let body = serde_json::to_vec(
                        &serde_json::json!({"requestId": request, "text": text}),
                    )
                    .map_err(|_| "Cannot encode Nest prompt")?;
                    let _: serde_json::Value = connection
                        .read(&format!("/chats/{id}/input"), Some(&body))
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
        let mut text = "# Nest sessions\n\nUse `:nest ID` to attach, or `:nestnew` to start in a Git checkout.\n\n".to_owned();
        for session in catalog.sessions.into_iter().take(200) {
            let title = session
                .title
                .as_deref()
                .map_or_else(|| "Untitled".into(), literal);
            let checkout = session
                .checkout
                .as_deref()
                .map_or_else(|| "Home".into(), literal);
            text.push_str(&format!("- **{}** · {title} · {checkout}\n", session.id));
            if text.len() >= TRANSCRIPT_LIMIT {
                return Err("Nest session list exceeds the display limit".into());
            }
        }
        render_nest([text.as_str()])
            .map(Outcome::Sessions)
            .map_err(|error| error.to_string())
    }

    async fn transcript(&self, id: u64) -> Result<Outcome, String> {
        let view: View = self.read(&format!("/chats/{id}/view"), None).await?;
        if view.conversation.id != id {
            return Err("Nest returned a different conversation".into());
        }
        let sections = view.markdown_sections();
        let document =
            render_nest(sections.iter().map(String::as_str)).map_err(|error| error.to_string())?;
        Ok(Outcome::Transcript {
            id,
            document,
            busy: view.progress.busy,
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
struct Conversation {
    id: u64,
}

#[derive(Deserialize)]
struct View {
    conversation: Conversation,
    entries: Vec<Entry>,
    before: Option<u64>,
    progress: Progress,
}

#[derive(Deserialize)]
struct Progress {
    busy: bool,
    phase: String,
}

#[derive(Deserialize)]
struct Entry {
    model: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: Content,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Deserialize)]
struct Block {
    text: Option<String>,
}

impl View {
    fn markdown_sections(&self) -> Vec<String> {
        let heading = format!(
            "# Nest · Conversation {}\n\nEnter opens the draft. `:nest` lists sessions.\n\n",
            self.conversation.id
        );
        let mut tail = Vec::new();
        let mut remaining = TRANSCRIPT_LIMIT - heading.len();
        let mut trimmed = self.before.is_some();
        for message in self
            .entries
            .iter()
            .rev()
            .flat_map(|entry| entry.model.iter().rev())
        {
            let label = match message.role.as_str() {
                "assistant" => "Nest",
                "user" => "You",
                _ => continue,
            };
            let parts: Vec<_> = match &message.content {
                Content::Text(text) => vec![text.as_str()],
                Content::Blocks(blocks) => blocks
                    .iter()
                    .filter_map(|block| block.text.as_deref())
                    .collect(),
            };
            if parts.is_empty() {
                continue;
            }
            let body = parts.join("\n\n");
            let message = format!("## {label}\n\n{body}\n\n");
            let Some(budget) = remaining.checked_sub(message.len() + 70) else {
                trimmed = true;
                break;
            };
            remaining = budget;
            tail.push(message);
        }
        let mut sections = vec![heading];
        if trimmed {
            sections.push("*Only the newest messages are shown.*\n\n".into());
        }
        sections.extend(tail.into_iter().rev());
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
    fn transcript_renders_markdown_in_both_roles_and_isolates_unclosed_fences() {
        let view: View = serde_json::from_value(serde_json::json!({
            "conversation": {"id": 7}, "before": 2,
            "progress": {"busy": false, "phase": "idle"},
            "entries": [{"model": [
                {"role": "user", "content": "Explain **bold**\n\n- First\n- Second\n\n```text\nfrom prompt"},
                {"role": "assistant", "content": [{"type": "toolCall", "name": "internal"},
                    {"type": "text", "text": "This is **bold**.\n\n```text\nfrom code\n```"}]},
                {"role": "toolResult", "content": [{"type": "text", "text": "hidden payload"}]}
            ]}]
        }))
        .unwrap();
        let sections = view.markdown_sections();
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
        assert!(!text.contains("hidden payload"));
    }
}
