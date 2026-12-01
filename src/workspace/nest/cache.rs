//! Derive transcript warnings from Nest's optional, committed measurement feed.
use std::{collections::BTreeMap, time::Duration};

use serde::Deserialize;

use super::{Connection, View};

const MAX_PAGES: usize = 4;
const TELEMETRY_BUDGET: Duration = Duration::from_millis(650);
const MIN_LOSS_TOKENS: u64 = 1024;

#[derive(Default)]
pub(super) struct Warnings(BTreeMap<u64, u64>);

impl Warnings {
    pub(super) fn section(&self, entry: u64) -> Option<String> {
        let tokens = self.0.get(&entry)?;
        Some(format!(
            "**Cache miss (estimated):** {tokens} input tokens not reused.\n\n"
        ))
    }
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Measurement>,
    before: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Measurement {
    Model {
        conversation: u64,
        entry: u64,
        message: u64,
        #[serde(flatten)]
        sample: Sample,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    provider: String,
    model: String,
    stop_reason: String,
    usage: Usage,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    input: u64,
    cache_read: u64,
    cache_write: u64,
}

#[derive(Default)]
struct Samples(BTreeMap<(u64, u64), Sample>);

impl Samples {
    fn add(&mut self, branch: u64, items: Vec<Measurement>) {
        for item in items {
            if let Measurement::Model {
                conversation,
                entry,
                message,
                sample,
            } = item
                && conversation == branch
            {
                self.0.entry((entry, message)).or_insert(sample);
            }
        }
    }

    fn warnings(&self, view: &View) -> Warnings {
        let mut warnings = Warnings::default();
        let mut baseline: Option<Baseline<'_>> = None;
        for entry in &view.entries {
            let Some(id) = entry
                .id
                .filter(|_| entry.conversation == Some(view.conversation.id))
            else {
                continue;
            };
            if matches!(entry.kind.as_str(), "pi.compaction" | "pi.reset") {
                baseline = None;
            }
            for (_, sample) in self.0.range((id, 0)..=(id, u64::MAX)) {
                let Some(next) = sample.baseline(baseline) else {
                    continue;
                };
                if let Some(previous) = baseline.filter(|previous| previous.model == next.model)
                    && next.cache_seen
                {
                    let lost = previous
                        .tokens
                        .min(next.tokens)
                        .saturating_sub(sample.usage.cache_read);
                    if lost > MIN_LOSS_TOKENS {
                        let total = warnings.0.entry(id).or_default();
                        *total = total.saturating_add(lost);
                    }
                }
                baseline = Some(next);
            }
        }
        warnings
    }
}

#[derive(Clone, Copy)]
struct Baseline<'a> {
    model: (&'a str, &'a str),
    tokens: u64,
    cache_seen: bool,
}

impl Sample {
    fn baseline<'a>(&'a self, previous: Option<Baseline<'_>>) -> Option<Baseline<'a>> {
        if matches!(self.stop_reason.as_str(), "error" | "aborted") {
            return None;
        }
        let usage = &self.usage;
        let tokens = usage
            .input
            .checked_add(usage.cache_read)?
            .checked_add(usage.cache_write)?;
        let model = (self.provider.as_str(), self.model.as_str());
        let cache_seen = usage.cache_read > 0
            || usage.cache_write > 0
            || previous.is_some_and(|previous| previous.model == model && previous.cache_seen);
        (tokens > 0).then_some(Baseline {
            model,
            tokens,
            cache_seen,
        })
    }
}

impl Connection {
    pub(super) async fn cache_warnings(&self, view: &View) -> Warnings {
        let branch = view.conversation.id;
        let mut ids = view
            .entries
            .iter()
            .filter_map(|entry| entry.id.filter(|_| entry.conversation == Some(branch)));
        let Some(oldest) = ids.next() else {
            return Warnings::default();
        };
        let newest = ids.next_back().unwrap_or(oldest);
        let Some(mut before) = newest.checked_add(1) else {
            return Warnings::default();
        };
        let mut samples = Samples::default();
        // Missing/unsupported telemetry must not prevent the transcript from opening.
        let _ = tokio::time::timeout(TELEMETRY_BUDGET, async {
            for _ in 0..MAX_PAGES {
                let route = format!("/chats/{branch}/measurements?before={before}");
                let Ok(page) = self.read::<Page>(&route, None).await else {
                    break;
                };
                samples.add(branch, page.items);
                let Some(next) = page.before.filter(|&next| oldest < next && next < before) else {
                    break;
                };
                before = next;
            }
        })
        .await;
        samples.warnings(view)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::document::rendered_markdown::render_nest;

    fn entry(id: u64, conversation: u64, kind: &str, model: Value) -> Value {
        json!({"id": id, "conversationId": conversation, "kind": kind, "model": model})
    }

    fn measure(entry: u64, message: u64, conversation: u64, model: &str, read: u64) -> Value {
        json!({"kind": "model", "conversation": conversation, "entry": entry, "message": message,
            "provider": "example", "model": model, "stopReason": "stop",
            "usage": {"input": 3000 - read, "cacheRead": read, "cacheWrite": 0}})
    }

    fn view(entries: Vec<Value>) -> View {
        serde_json::from_value(json!({"conversation": {"id": 7}, "before": null,
            "progress": {"busy": false, "phase": "idle"}, "entries": entries}))
        .unwrap()
    }

    #[test]
    fn estimates_only_material_lost_reuse_within_the_same_context() {
        let view = view(
            (1..=15)
                .map(|id| {
                    let branch = if id == 1 { 6 } else { 7 };
                    let kind = match id {
                        8 => "pi.compaction",
                        14 => "pi.reset",
                        _ => "pi.assistant",
                    };
                    entry(id, branch, kind, json!([]))
                })
                .collect(),
        );
        let mut aborted = measure(6, 0, 7, "model", 0);
        aborted["stopReason"] = json!("aborted");
        let mut samples = Samples::default();
        samples.add(
            7,
            serde_json::from_value(json!([
                measure(15, 0, 7, "next", 0),        // Reset clears the baseline.
                measure(13, 1, 7, "next", 1500),     // Second miss in the same entry.
                measure(13, 0, 7, "next", 0),
                measure(12, 0, 7, "next", 3000),
                measure(11, 0, 7, "next", 0),        // A model change clears the baseline.
                measure(10, 0, 7, "model", 3000),
                measure(9, 0, 7, "model", 0),        // Compaction clears the baseline.
                measure(7, 0, 7, "model", 1200),     // Partial hit loses 1800 tokens.
                aborted,
                {"kind": "tool", "entry": 6},
                measure(5, 0, 7, "model", 1976),     // Exactly 1024 is not warned.
                measure(4, 0, 7, "model", 3000),
                measure(3, 0, 7, "model", 0),        // No cache evidence yet.
                measure(2, 0, 7, "model", 0),        // Not compared with inherited work.
                measure(1, 0, 6, "model", 3000)
            ]))
            .unwrap(),
        );
        assert_eq!(
            samples.warnings(&view).0,
            BTreeMap::from([(7, 1800), (13, 4500)])
        );
    }

    #[test]
    fn renders_warnings_at_each_entry_even_when_the_reply_is_only_tools() {
        let view = view(vec![
            entry(
                10,
                7,
                "pi.assistant",
                json!([{"role":"assistant", "content":"```\nUnclosed fence"}]),
            ),
            entry(
                20,
                7,
                "pi.assistant",
                json!([{"role":"assistant", "content":[{"type":"toolCall"}]}]),
            ),
            entry(
                30,
                7,
                "pi.assistant",
                json!([{"role":"assistant", "content":"Final answer"}]),
            ),
        ]);
        let mut samples = Samples::default();
        // Next page can overlap harmlessly; the same measurement is only used once.
        for items in [
            json!([measure(30, 0, 7, "model", 0), measure(20, 0, 7, "model", 0)]),
            json!([
                measure(20, 0, 7, "model", 0),
                measure(10, 0, 7, "model", 3000)
            ]),
        ] {
            samples.add(7, serde_json::from_value(items).unwrap());
        }
        let sections = view.markdown_sections(&[], &samples.warnings(&view));
        let document = render_nest(sections.iter().map(String::as_str)).unwrap();
        let text = document.snapshot().to_string();
        let label = "Cache miss (estimated): 3000 input tokens not reused.";
        let warnings: Vec<_> = text.match_indices(label).map(|(index, _)| index).collect();
        assert_eq!(warnings.len(), 2);
        assert!(text.find("Unclosed fence").unwrap() < warnings[0]);
        assert!(warnings[1] < text.find("Final answer").unwrap());
        assert_ne!(
            document.rendered_markdown().unwrap().marks_at(warnings[0]),
            0
        );
        let sections = view.markdown_sections(&[], &Warnings::default());
        assert!(
            !sections
                .iter()
                .any(|section| section.contains("Cache miss"))
        );
    }
}
