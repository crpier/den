//! Server-reported work, independent of whichever frontend presents it.
use serde_json::Value;
use std::time::{Duration, Instant};
const MAX_TASKS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Number(i64),
    Text(String),
}

#[derive(Clone, Debug)]
pub struct Work {
    token: Token,
    pub title: String,
    pub message: Option<String>,
    pub percentage: Option<u8>,
    pub finished_at: Option<Instant>,
    batch_finished_at: Option<Instant>,
}

impl Work {
    pub(crate) fn completion_deadline(
        &self,
        linger: Duration,
        final_linger: Duration,
    ) -> Option<Instant> {
        let deadline = self.finished_at? + linger;
        Some(
            self.batch_finished_at
                .map_or(deadline, |end| deadline.min(end + final_linger)),
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    tasks: Vec<Work>,
}

impl Progress {
    pub fn tasks(&self) -> &[Work] {
        &self.tasks
    }

    pub(crate) fn update(&mut self, params: &Value, now: Instant) -> bool {
        let token = match &params["token"] {
            Value::String(text) if text.len() <= 256 => Token::Text(text.clone()),
            Value::Number(number) => match number.as_i64() {
                Some(number) => Token::Number(number),
                None => return false,
            },
            _ => return false,
        };
        let value = &params["value"];
        let index = self.tasks.iter().position(|task| task.token == token);
        let message = || short_text(&value["message"]);
        let percentage = || {
            value["percentage"]
                .as_u64()
                .filter(|&n| n <= 100)
                .map(|n| n as u8)
        };
        match value["kind"].as_str() {
            Some("begin") => {
                let Some(title) = short_text(&value["title"]) else {
                    return false;
                };
                let task = Work {
                    token,
                    title,
                    message: message(),
                    percentage: percentage(),
                    finished_at: None,
                    batch_finished_at: None,
                };
                if let Some(index) = index {
                    self.tasks[index] = task;
                } else {
                    if self.tasks.len() == MAX_TASKS {
                        let Some((oldest, _)) = self
                            .tasks
                            .iter()
                            .enumerate()
                            .filter_map(|(i, task)| Some((i, task.finished_at?)))
                            .min_by_key(|&(_, ended)| ended)
                        else {
                            return false;
                        };
                        self.tasks.remove(oldest);
                    }
                    self.tasks.push(task);
                }
                true
            }
            Some("report" | "end") => {
                let Some(task) = index
                    .map(|index| &mut self.tasks[index])
                    .filter(|task| task.finished_at.is_none())
                else {
                    return false;
                };
                if value["kind"] == "end" {
                    task.finished_at = Some(now);
                    task.message = message();
                    task.percentage = None;
                    if self.tasks.iter().all(|task| task.finished_at.is_some()) {
                        for task in &mut self.tasks {
                            // Preserve the prior batch's deadline if another batch already ran.
                            task.batch_finished_at.get_or_insert(now);
                        }
                    }
                    return true;
                }
                let (message, percentage) = (message(), percentage());
                let changed = message
                    .as_ref()
                    .is_some_and(|text| task.message.as_ref() != Some(text))
                    || percentage.is_some_and(|value| task.percentage != Some(value));
                if message.is_some() {
                    task.message = message;
                }
                if percentage.is_some() {
                    task.percentage = percentage;
                }
                changed
            }
            _ => false,
        }
    }
}

fn short_text(value: &Value) -> Option<String> {
    let text: String = value.as_str()?.chars().take(160).collect();
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interleaved_tasks_preserve_identity_and_completed_rows() {
        let now = Instant::now();
        let mut progress = Progress::default();
        let mut update =
            |token, value| progress.update(&json!({"token": token, "value": value}), now);
        assert!(!update(json!(1), json!({"kind":"report","percentage":50})));
        assert!(update(
            json!(1),
            json!({"kind":"begin","title":"Scan","percentage":10})
        ));
        assert!(update(json!("1"), json!({"kind":"begin","title":"Build"})));
        assert!(update(
            json!(1),
            json!({"kind":"report","percentage":50,"message":"Roots"})
        ));
        assert!(!update(json!(1), json!({"kind":"report","percentage":101})));
        assert!(update(
            json!("1"),
            json!({"kind":"end","message":"Complete"})
        ));
        assert!(!update(
            json!("1"),
            json!({"kind":"report","percentage":60})
        ));
        assert_eq!(progress.tasks[0].percentage, Some(50));
        assert_eq!(progress.tasks[0].message.as_deref(), Some("Roots"));
        assert_eq!(progress.tasks[1].finished_at, Some(now));
    }

    #[test]
    fn limit_preserves_active_work_and_reuses_completed_slots() {
        let now = Instant::now();
        let mut progress = Progress::default();
        for id in 0..MAX_TASKS {
            assert!(progress.update(
                &json!({"token":id,"value":{"kind":"begin","title":"Work"}}),
                now
            ));
        }
        let extra = json!({"token":"extra","value":{"kind":"begin","title":"New"}});
        assert!(!progress.update(&extra, now));
        assert!(progress.update(&json!({"token":0,"value":{"kind":"end"}}), now));
        assert!(progress.update(&extra, now));
        assert_eq!(progress.tasks.len(), MAX_TASKS);
        assert_eq!(progress.tasks.last().unwrap().title, "New");
    }
}
