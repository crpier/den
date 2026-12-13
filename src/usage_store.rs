//! Versioned, private command counts. Merge only this instance's increments.
use den::{state_file::PrivateFile, workspace::UsageCounts};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

const VERSION: u32 = 2;
// The non-ASCII separator reserves names that could not occur in v1 files.
const V1_AMBIGUOUS_IDS: [(&str, &str); 3] = [
    ("Normal e", "Legacy v1 — Normal e"),
    ("Normal E", "Legacy v1 — Normal E"),
    ("Normal gd", "Legacy v1 — Normal gd"),
];
const STATE_FILE: PrivateFile = PrivateFile::new(
    "counts.json",
    "counts.lock",
    256 * 1024,
    io::ErrorKind::Other,
    "command usage state exceeds size limit",
);

#[derive(Serialize, Deserialize)]
struct State {
    version: u32,
    counts: UsageCounts,
}

pub fn load(dir: &Path) -> io::Result<UsageCounts> {
    let Some(bytes) = STATE_FILE.read(dir)? else {
        return Ok(UsageCounts::new());
    };
    let mut state: State = serde_json::from_slice(&bytes)?;
    if !matches!(state.version, 1 | VERSION)
        || state.counts.keys().any(|id| !valid_id(id, state.version))
    {
        return Err(io::Error::other(
            "invalid or unsupported command usage state",
        ));
    }
    if state.version == 1 {
        // The old parser dropped Space from Explorer and repository changes.
        // Archive the mixed totals outside the binding inventory.
        for (ambiguous, legacy) in V1_AMBIGUOUS_IDS {
            if let Some(total) = state.counts.remove(ambiguous) {
                state.counts.insert(legacy.into(), total);
            }
        }
    }
    Ok(state.counts)
}

fn valid_id(id: &str, version: u32) -> bool {
    if version == VERSION && V1_AMBIGUOUS_IDS.iter().any(|&(_, legacy)| id == legacy) {
        return true;
    }
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic())
}

pub fn merge(dir: &Path, delta: UsageCounts) -> io::Result<()> {
    if delta.is_empty() {
        return Ok(());
    }
    let file = STATE_FILE.lock(dir)?;
    let mut counts = load(dir)?;
    for (id, amount) in delta {
        let count = counts.entry(id).or_default();
        *count = count.saturating_add(amount);
    }
    file.replace(|output| {
        serde_json::to_writer(
            output,
            &State {
                version: VERSION,
                counts,
            },
        )?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use den::{document::Document, editing::Input, workspace::Workspace};

    #[test]
    fn ambiguous_v1_totals_survive_merges_without_crediting_active_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::fs::write(
            dir.join("counts.json"),
            br#"{"version":1,"counts":{"Normal e":8,"Normal E":4,"Normal gd":9,
                "Normal j":10,"Normal <Space>y$":2,"Normal ps":11}}"#,
        )
        .unwrap();
        let mut expected = UsageCounts::from([
            ("Legacy v1 — Normal e".into(), 8),
            ("Legacy v1 — Normal E".into(), 4),
            ("Legacy v1 — Normal gd".into(), 9),
            ("Normal j".into(), 10),
            ("Normal <Space>y$".into(), 2),
            ("Normal ps".into(), 11),
        ]);
        assert_eq!(load(dir).unwrap(), expected);
        let delta = UsageCounts::from([
            ("Normal e".into(), 1),
            ("Normal <Space>e".into(), 2),
            ("Normal E".into(), 3),
            ("Normal <Space>E".into(), 4),
            ("Normal gd".into(), 5),
            ("Normal gD".into(), 6),
        ]);
        merge(dir, delta.clone()).unwrap();
        expected.extend(delta);
        assert_eq!(load(dir).unwrap(), expected);

        merge(
            dir,
            UsageCounts::from([("Normal e".into(), 2), ("Normal j".into(), 3)]),
        )
        .unwrap();
        expected.extend([("Normal e".into(), 3), ("Normal j".into(), 13)]);
        let counts = load(dir).unwrap();
        assert_eq!(counts, expected);

        let mut workspace = Workspace::new(Document::from_text(""));
        workspace.set_usage_baseline(counts);
        for key in ":usage".chars() {
            workspace.handle(Input::Char(key));
        }
        workspace.handle(Input::Enter);
        let (rows, _) = workspace.usage_report().unwrap();
        assert!(rows.iter().any(|row| row.trim() == "3  Normal e"));
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("Legacy v1") || row.ends_with("  Normal ps"))
        );
    }

    #[test]
    fn concurrent_instances_add_their_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::thread::scope(|scope| {
            scope.spawn(|| merge(dir, UsageCounts::from([("Normal j".into(), 3)])).unwrap());
            scope.spawn(|| {
                merge(
                    dir,
                    UsageCounts::from([("Normal j".into(), 4), (":q".into(), 1)]),
                )
                .unwrap()
            });
        });
        assert_eq!(
            load(dir).unwrap(),
            UsageCounts::from([("Normal j".into(), 7), (":q".into(), 1)])
        );
    }
}
