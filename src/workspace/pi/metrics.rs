//! Pi usage and timing, kept independent of transcript projection and input ownership.
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::Value;
use tokio::time::Instant;

#[derive(Clone, Debug, Default)]
pub struct PiSessionStats {
    pub(crate) context: Option<(Option<u64>, u64)>,
    pub(crate) context_estimated: bool,
    pub(crate) input: Option<u64>,
    pub(crate) output: Option<u64>,
    pub(crate) cache_read: Option<u64>,
    pub(crate) cache_write: Option<u64>,
    pub(crate) total: Option<u64>,
    pub(crate) cost: Option<f64>,
}

impl PiSessionStats {
    pub(super) fn parse(value: &Value) -> Self {
        let usage = &value["tokens"];
        let context = &value["contextUsage"];
        Self {
            context: context["contextWindow"]
                .as_u64()
                .filter(|&window| window > 0)
                .map(|window| (context["tokens"].as_u64(), window)),
            context_estimated: false,
            input: usage["input"].as_u64(),
            output: usage["output"].as_u64(),
            cache_read: usage["cacheRead"].as_u64(),
            cache_write: usage["cacheWrite"].as_u64(),
            total: usage["total"].as_u64(),
            cost: nonnegative(&value["cost"]),
        }
    }

    pub(in crate::workspace) fn set_compaction_context(
        &mut self,
        estimated: Option<u64>,
        model_window: Option<u64>,
    ) {
        let window = model_window.or(self.context.map(|(_, window)| window));
        self.context = window.map(|window| (estimated, window));
        self.context_estimated = estimated.is_some() && self.context.is_some();
    }
}

#[derive(Default)]
pub(super) struct TurnMetrics {
    started: Option<Instant>,
    request: Option<Instant>,
    first_output: Option<Instant>,
    ttft: Duration,
    samples: u64,
    streaming: Duration,
    streamed_tokens: u64,
    output: Option<u64>,
    cost: Option<f64>,
    last_assistant: Option<u64>,
    responses: u64,
}

impl TurnMetrics {
    pub(super) fn observe(&mut self, event: &Value, now: Instant) {
        match event["type"].as_str() {
            // Low-level retries can emit another agent_start before settlement.
            Some("agent_start") => {
                self.started.get_or_insert(now);
            }
            Some("turn_start") => {
                self.started.get_or_insert(now);
                self.request = Some(now);
                self.first_output = None;
            }
            Some("message_update") if self.first_output.is_none() => {
                let update = &event["assistantMessageEvent"];
                let first = match update["type"].as_str() {
                    Some("toolcall_start") => true,
                    Some("text_delta" | "thinking_delta" | "toolcall_delta") => update["delta"]
                        .as_str()
                        .is_some_and(|delta| !delta.is_empty()),
                    _ => false,
                };
                if first && let Some(request) = self.request {
                    self.first_output = Some(now);
                    self.ttft += now.saturating_duration_since(request);
                    self.samples += 1;
                }
            }
            Some("message_end")
                if event["message"]["role"] == "assistant" && self.started.is_some() =>
            {
                let message = &event["message"];
                self.responses += 1;
                self.last_assistant = message["timestamp"].as_u64();
                if let Some(output) = message["usage"]["output"].as_u64() {
                    self.output = Some(self.output.unwrap_or_default().saturating_add(output));
                    if let Some(first) = self.first_output {
                        self.streaming += now
                            .saturating_duration_since(first)
                            .max(Duration::from_millis(1));
                        self.streamed_tokens = self.streamed_tokens.saturating_add(output);
                    }
                }
                if let Some(cost) = nonnegative(&message["usage"]["cost"]["total"]) {
                    self.cost = finite(self.cost.unwrap_or_default() + cost);
                }
                self.first_output = None;
                self.request = None;
            }
            _ => {}
        }
    }

    pub(super) fn finish(
        &mut self,
        now: Instant,
        wall: SystemTime,
    ) -> Option<(Option<u64>, String)> {
        let turn = std::mem::take(self);
        if turn.responses == 0 {
            return None;
        }
        let start = turn.started?;
        let ended = wall.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs());
        Some((
            turn.last_assistant,
            format_turn(
                now.saturating_duration_since(start).as_secs_f64(),
                turn.output,
                (!turn.streaming.is_zero())
                    .then(|| turn.streamed_tokens as f64 / turn.streaming.as_secs_f64()),
                (turn.samples > 0).then(|| turn.ttft.as_secs_f64() / turn.samples as f64),
                turn.cost,
                ended,
                true,
            ),
        ))
    }
}

fn finite(value: f64) -> Option<f64> {
    (value.is_finite() && value >= 0.0).then_some(value)
}
fn nonnegative(value: &Value) -> Option<f64> {
    finite(value.as_f64()?)
}

fn format_turn(
    seconds: f64,
    output: Option<u64>,
    rate: Option<f64>,
    ttft: Option<f64>,
    cost: Option<f64>,
    ended: Option<u64>,
    measured_at_rpc: bool,
) -> String {
    let mut parts = vec![format!("⏱ {}", duration(seconds))];
    if let Some(output) = output {
        parts.push(format!("{} output tokens", grouped(output)));
    }
    if let Some(rate) = rate {
        parts.push(format!("{rate:.1} tok/s avg"));
    }
    if let Some(ttft) = ttft {
        let source = if measured_at_rpc { "~" } else { "" };
        parts.push(format!("{source}{} TTFT avg", duration(ttft)));
    }
    if let Some(cost) = cost {
        parts.push(format!("${cost:.4}"));
    }
    if let Some(ended) = ended {
        parts.push(format!(
            "{:02}:{:02}:{:02} UTC",
            ended / 3600 % 24,
            ended / 60 % 60,
            ended % 60
        ));
    }
    format!("*{}*", parts.join(" · "))
}

fn duration(seconds: f64) -> String {
    if seconds < 1.0 {
        format!("{:.0}ms", seconds * 1000.0)
    } else if seconds < 10.0 {
        format!("{seconds:.1}s")
    } else if seconds <= 60.0 {
        format!("{seconds:.0}s")
    } else {
        let seconds = seconds.round() as u64;
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut result = String::new();
    for (i, digit) in digits.bytes().enumerate() {
        if i != 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(char::from(digit));
    }
    result
}

// Read only the tail, so an old or oversized session can't add another huge
// RPC history request. Match saved custom entries through their parent links.
const HISTORY_BYTES: u64 = 512 * 1024;

pub(super) fn saved_turns(path: &Path) -> io::Result<HashMap<u64, String>> {
    let mut file = crate::state_file::open_regular(OpenOptions::new().read(true), path)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(HISTORY_BYTES);
    file.seek(SeekFrom::Start(start.saturating_sub(1)))?;
    let mut bytes = Vec::new();
    file.take(HISTORY_BYTES + 1).read_to_end(&mut bytes)?;
    let mut parents = HashMap::new();
    let mut customs = Vec::new();
    for line in bytes
        .split_inclusive(|&byte| byte == b'\n')
        .skip(usize::from(start != 0))
    {
        if !line.ends_with(b"\n") {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(id) = entry["id"].as_str() else {
            continue;
        };
        let parent = entry["parentId"].as_str().map(str::to_owned);
        let assistant = (entry["type"] == "message" && entry["message"]["role"] == "assistant")
            .then(|| entry["message"]["timestamp"].as_u64())
            .flatten();
        if entry["type"] == "custom" && entry["customType"] == "turn-stats" {
            let data = &entry["data"];
            if let Some(duration) =
                nonnegative(&data["durationMs"]).filter(|&ms| ms <= u32::MAX.into())
            {
                let label = format_turn(
                    duration / 1000.0,
                    data["outputTokens"].as_u64(),
                    nonnegative(&data["tokensPerSecond"]),
                    nonnegative(&data["averageTtftMs"]).map(|ms| ms / 1000.0),
                    nonnegative(&data["estimatedCostUsd"]),
                    data["endedAt"].as_u64().map(|ms| ms / 1000),
                    false,
                );
                customs.push((parent.clone(), label));
            }
        }
        parents.insert(id.to_owned(), (parent, assistant));
    }
    let mut result = HashMap::new();
    for (parent, label) in customs {
        let mut next = parent.as_ref();
        for _ in 0..64 {
            let Some((parent, assistant)) = next.and_then(|id| parents.get(id)) else {
                break;
            };
            if let Some(timestamp) = assistant {
                result.insert(*timestamp, label);
                break;
            }
            next = parent.as_ref();
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timing_accumulates_responses_but_excludes_tool_time_from_rate() {
        let mut metrics = TurnMetrics::default();
        let start = Instant::now();
        let mut event = |ms, payload| metrics.observe(&payload, start + Duration::from_millis(ms));
        event(0, json!({"type":"agent_start"}));
        event(100, json!({"type":"turn_start"}));
        event(
            120,
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_start"}}),
        );
        event(
            200,
            json!({"type":"message_update","assistantMessageEvent":{"type":"toolcall_start"}}),
        );
        event(
            400,
            json!({"type":"message_end","message":{"role":"assistant","timestamp":1,"usage":{"output":12,"cost":{"total":0.01}}}}),
        );
        event(900, json!({"type":"turn_start"}));
        event(
            1200,
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hello"}}),
        );
        event(
            1500,
            json!({"type":"message_end","message":{"role":"assistant","timestamp":2,"usage":{"output":13,"cost":{"total":0.002}}}}),
        );
        let (at, row) = metrics
            .finish(
                start + Duration::from_secs(2),
                UNIX_EPOCH + Duration::from_secs(3723),
            )
            .unwrap();
        assert_eq!(at, Some(2));
        assert_eq!(
            row,
            "*⏱ 2.0s · 25 output tokens · 50.0 tok/s avg · ~200ms TTFT avg · $0.0120 · 01:02:03 UTC*"
        );
        assert!(metrics.finish(start, UNIX_EPOCH).is_none());
    }

    #[test]
    fn saved_turn_stats_attach_only_to_their_own_branch() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), concat!(
            "{\"type\":\"message\",\"id\":\"a\",\"message\":{\"role\":\"assistant\",\"timestamp\":11}}\n",
            "{\"type\":\"message\",\"id\":\"b\",\"message\":{\"role\":\"assistant\",\"timestamp\":22}}\n",
            "{\"type\":\"message\",\"id\":\"tool\",\"parentId\":\"a\",\"message\":{\"role\":\"toolResult\"}}\n",
            "{\"type\":\"custom\",\"id\":\"meta\",\"parentId\":\"tool\",\"customType\":\"turn-stats\",\"data\":{\"durationMs\":1000,\"averageTtftMs\":30}}\n",
        )).unwrap();
        let turns = saved_turns(tmp.path()).unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[&11], "*⏱ 1.0s · 30ms TTFT avg*");
    }
}
