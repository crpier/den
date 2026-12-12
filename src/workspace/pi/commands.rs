//! Bounded decoding for the native `get_commands` response.
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiCommandKind {
    Action,
    Skill,
    Template,
    Extension,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PiDiscoveredCommand {
    pub(crate) label: String,
    pub(crate) kind: PiCommandKind,
    pub(crate) detail: String,
    pub(crate) origin: Option<String>,
}

pub(super) fn oversized_request(header: &[u8]) -> Option<u64> {
    let command = b"\"command\":\"get_commands\"";
    if !header.windows(command.len()).any(|field| field == command) {
        return None;
    }
    let id = b"\"id\":\"commands:";
    let start = header.windows(id.len()).position(|field| field == id)? + id.len();
    let tail = &header[start..];
    let end = tail.iter().position(|&byte| byte == b'"')?;
    std::str::from_utf8(&tail[..end]).ok()?.parse().ok()
}

pub(super) fn available_commands(value: &Value) -> Result<Vec<PiDiscoveredCommand>, String> {
    let rows = value
        .as_array()
        .ok_or("Pi returned an invalid command list")?;
    if rows.len() > 4096 {
        return Err("Pi’s command list exceeds Den’s discovery limit".into());
    }
    let mut commands = Vec::new();
    for row in rows {
        let kind = match row["source"].as_str() {
            Some("skill") => PiCommandKind::Skill,
            Some("prompt") => PiCommandKind::Template,
            Some("extension") => PiCommandKind::Extension,
            _ => continue,
        };
        let Some(name) = row["name"].as_str().filter(|name| {
            !name.is_empty()
                && name.len() <= 192
                && name
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
                && (kind != PiCommandKind::Skill
                    || name
                        .strip_prefix("skill:")
                        .is_some_and(|tail| !tail.is_empty()))
        }) else {
            continue;
        };
        commands.push(PiDiscoveredCommand {
            label: format!("/{name}"),
            kind,
            detail: row["description"]
                .as_str()
                .map_or_else(String::new, super::brief),
            origin: row["sourceInfo"]["path"].as_str().map(super::brief),
        });
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pi_command_oversized_header_is_correlated_to_its_request() {
        let header = br#"{"id":"commands:42","type":"response","command":"get_commands","data": "#;
        assert_eq!(oversized_request(header), Some(42));
        assert_eq!(
            oversized_request(br#"{"id":"commands:42","command":"get_state"}"#),
            None
        );
        assert_eq!(
            oversized_request(br#"{"id":"commands:wrong","command":"get_commands"}"#),
            None
        );
    }

    #[test]
    fn pi_command_decode_only_named_native_resources() {
        let list = available_commands(&json!([
            {"source":"skill", "name":"skill:review", "description":"Review code", "sourceInfo":{"path":"/repo/review/SKILL.md"}},
            {"source":"prompt", "name":"check-tests"},
            {"source":"extension", "name":"notify"},
            {"source":"builtin", "name":"settings"},
            {"source":"extension", "name":"foo/bar"},
            {"source":"extension", "name":"line\nbreak"},
            {"source":"skill", "name":"skill:"},
        ])).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(
            list[0],
            PiDiscoveredCommand {
                label: "/skill:review".into(),
                kind: PiCommandKind::Skill,
                detail: "Review code".into(),
                origin: Some("/repo/review/SKILL.md".into()),
            }
        );
        assert_eq!(list[1].kind, PiCommandKind::Template);
        assert_eq!(list[2].kind, PiCommandKind::Extension);
        assert!(available_commands(&Value::Null).is_err());
    }

    #[tokio::test]
    async fn pi_command_rpc_uses_get_commands_and_ignores_stale_wire_ids() {
        use crate::workspace::pi::{PiAction, PiEvent, run_child};
        use std::{process::Stdio, time::Duration};
        use tokio::{process::Command, sync::mpsc, time::timeout};

        let script = r#"
            while IFS= read -r line; do
                case "$line" in
                    *'"type":"get_messages"'*)
                        echo '{"type":"response","id":"history","success":true,"data":{"messages":[]}}';;
                    *'"type":"get_state"'*)
                        echo '{"type":"response","id":"state","success":true,"data":{"isStreaming":false}}';;
                    *'"type":"get_session_stats"'*) ;;
                    *'"id":"commands:7"'*'"type":"get_commands"'*|*'"type":"get_commands"'*'"id":"commands:7"'*)
                        echo '{"type":"response","id":"commands:6","command":"get_commands","success":true,"data":{"commands":[]}}'
                        echo '{"type":"response","id":"commands:7","command":"get_commands","success":true,"data":{"commands":[{"source":"extension","name":"notify"}]}}';;
                    *) exit 3;;
                esac
            done
        "#;
        let child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (actions, inbox) = mpsc::channel(8);
        let (updates, mut events) = mpsc::channel(32);
        let worker = tokio::spawn(async move { run_child(child, inbox, &updates, 11).await });
        let (generation, request, rows) = timeout(Duration::from_secs(3), async {
            loop {
                let update = events.recv().await.expect("mock Pi disconnected");
                match update.event {
                    PiEvent::Ready => actions.send(PiAction::DiscoverCommands(7)).await.unwrap(),
                    PiEvent::Commands { request, result } => {
                        break (update.generation, request, result.unwrap());
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("mock Pi command discovery timed out");
        assert_eq!(
            (generation, request, rows[0].label.as_str()),
            (11, 7, "/notify")
        );
        actions.send(PiAction::Shutdown).await.unwrap();
        worker.await.unwrap().unwrap();
    }
}
