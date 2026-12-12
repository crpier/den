use serde_json::{Value, json};
use tokio::time::Instant;

use super::{PiEvent, RPC_TIMEOUT, brief};

#[cfg(test)]
mod tests;

pub(super) struct LeafQuery {
    pub(super) wire: String,
    pub(super) deadline: Instant,
    request: u64,
}

impl LeafQuery {
    pub(super) fn new(wire: String, request: u64) -> Self {
        Self {
            wire,
            deadline: Instant::now() + RPC_TIMEOUT,
            request,
        }
    }

    pub(super) fn command(&self, since: &str) -> Value {
        // Request only entries appended after the indexed disk tail, not the whole tree.
        json!({"type":"get_entries", "id":self.wire, "since":since})
    }

    pub(super) fn response(self, message: &Value, now: Instant) -> PiEvent {
        if now >= self.deadline {
            return self.timed_out();
        }
        let result = if message["command"] != "get_entries" {
            Err("Unexpected Pi history reply".into())
        } else if message["success"] != true {
            Err(message["error"]
                .as_str()
                .map_or_else(|| "Pi history query failed".into(), brief))
        } else {
            match message["data"].get("leafId") {
                Some(Value::Null) => Ok(None),
                Some(Value::String(leaf)) if valid_entry_id(leaf) => Ok(Some(leaf.clone())),
                _ => Err("Pi returned an invalid history leaf ID".into()),
            }
        };
        self.finish(result)
    }

    pub(super) fn timed_out(self) -> PiEvent {
        self.finish(Err("Pi history query timed out".into()))
    }

    pub(super) fn finish(self, result: Result<Option<String>, String>) -> PiEvent {
        PiEvent::HistoryLeaf {
            request: self.request,
            result,
        }
    }

    pub(super) fn wire_in_header(prefix: &[u8]) -> Option<&str> {
        // Native Pi writes id/type/command ahead of data, even when entries are huge.
        let command = b"\"command\":\"get_entries\"";
        if !prefix.windows(command.len()).any(|field| field == command) {
            return None;
        }
        let marker = b"\"id\":\"";
        let start = prefix
            .windows(marker.len())
            .position(|field| field == marker)?
            + marker.len();
        let tail = &prefix[start..];
        let end = tail.iter().position(|&byte| byte == b'"')?;
        let wire = str::from_utf8(&tail[..end]).ok()?;
        wire.starts_with("history-leaf:").then_some(wire)
    }
}

pub(super) fn valid_entry_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}
