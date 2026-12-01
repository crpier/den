//! Diagnostic-only Ruff checks on a bounded Python snapshot.
use super::{DocumentId, Mode, Workspace, subprocess};
use crate::document::{Diagnostic, DiagnosticBatch, Severity};
use crop::Rope;
use serde::Deserialize;
use std::{ffi::OsStr, path::PathBuf, sync::Arc, time::Duration};
use tokio::time::timeout;
use unicode_segmentation::UnicodeSegmentation;

const LIMIT: usize = 1024 * 1024;
const MAX_ISSUES: usize = 256;
const MAX_LINE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RuffTarget(DocumentId, u64);

pub struct RuffCheck {
    target: RuffTarget,
    path: PathBuf,
    source: Rope,
}

pub struct RuffResult(RuffTarget, Arc<[Diagnostic]>);

impl Workspace {
    pub fn ruff_target(&self) -> Option<RuffTarget> {
        let extension = self.document.path()?.extension()?.to_str()?;
        (matches!(extension, "py" | "pyi")
            && self.document.len() <= LIMIT
            && self.modal.mode() != Mode::Insert)
            .then(|| RuffTarget(self.active_document_id(), self.document.revision()))
    }

    pub fn ruff_check(&self, target: RuffTarget) -> Option<RuffCheck> {
        (self.ruff_target() == Some(target)).then_some(())?;
        Some(RuffCheck {
            target,
            path: self.document.path()?.to_owned(),
            source: self.document.snapshot(),
        })
    }

    pub fn finish_ruff(&mut self, RuffResult(target, issues): RuffResult) {
        if self.ruff_target() == Some(target) {
            self.document.publish_ruff_diagnostics(
                Arc::new(DiagnosticBatch {
                    revision: target.1,
                    issues,
                }),
                false,
            );
        }
    }
}

impl RuffCheck {
    pub async fn run(self) -> RuffResult {
        let issues = timeout(Duration::from_secs(3), self.check())
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        RuffResult(self.target, issues.into())
    }

    async fn check(&self) -> Option<Vec<Diagnostic>> {
        let flags = [
            "check",
            "--no-fix",
            "--no-fix-only",
            "--no-cache",
            "--force-exclude",
            "--output-format=json",
            "--stdin-filename",
        ];
        let args: Vec<_> = flags
            .map(OsStr::new)
            .into_iter()
            .chain([self.path.as_os_str(), OsStr::new("-")])
            .collect();
        let source = self.source.to_string();
        let output = subprocess::run(
            "ruff",
            &args,
            self.path.parent()?,
            Some(source.as_bytes()),
            LIMIT,
        )
        .await
        .ok()?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            return None;
        }
        findings(&self.source, &output.stdout)
    }
}

#[derive(Deserialize)]
struct Finding {
    code: Option<String>,
    message: String,
    severity: Option<String>,
    location: Location,
    end_location: Location,
}

#[derive(Deserialize)]
struct Location {
    row: usize,
    column: usize,
}

fn findings(source: &Rope, json: &[u8]) -> Option<Vec<Diagnostic>> {
    let findings: Vec<Finding> = serde_json::from_slice(json).ok()?;
    let mut issues: Vec<_> = findings
        .into_iter()
        .take(MAX_ISSUES)
        .filter_map(|finding| {
            let (line, start) = position(source, finding.location, false)?;
            let (_, end) = position(source, finding.end_location, true)?;
            if end < start {
                return None;
            }
            // Ruff can call ordinary lint findings errors regardless of their
            // impact. Match the reference's distinction for editing feedback.
            let severity = if matches!(
                finding.code.as_deref(),
                Some("E902" | "E999" | "F821" | "invalid-syntax")
            ) || (finding.code.is_none()
                && finding.severity.as_deref() == Some("error"))
            {
                Severity::Error
            } else {
                Severity::Warning
            };
            let message = match finding.code.as_deref() {
                Some(code) => format!("{code}: {}", finding.message),
                None => finding.message,
            };
            Some(Diagnostic {
                range: start..end,
                line,
                severity,
                message: message.chars().take(512).collect(),
                source: Some("ruff".into()),
            })
        })
        .collect();
    issues.sort_by_key(|issue| (issue.line, issue.range.start, issue.severity));
    Some(issues)
}

fn position(source: &Rope, pos: Location, end: bool) -> Option<(usize, usize)> {
    let row = pos.row.checked_sub(1)?;
    let column = pos.column.checked_sub(1)?;
    if row == source.line_len()
        && column == 0
        && (source.is_empty() || source.byte(source.byte_len() - 1) == b'\n')
    {
        return Some((row, source.byte_len()));
    }
    if row >= source.line_len() {
        return None;
    }
    let line = source.line(row);
    if line.byte_len() > MAX_LINE_BYTES {
        return None;
    }
    let line = line.to_string();
    let line = line.strip_suffix('\r').unwrap_or(&line); // Rope lines omit LF, but may retain CR.
    let mut scalars = line.char_indices().map(|(at, _)| at).chain([line.len()]);
    let at = scalars.nth(column)?;
    let offset = line
        .grapheme_indices(true)
        .find_map(|(start, text)| {
            let stop = start + text.len();
            (start <= at && at < stop).then_some(if end && at > start { stop } else { start })
        })
        .unwrap_or(at);
    Some((row, source.byte_of_line(row) + offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruff_positions_use_unicode_scalars_and_snap_to_complete_graphemes() {
        let source = Rope::from("é e\u{301} x\r\n");
        let issues = findings(&source, br#"[
            {"code":"F821","message":"Undefined name","location":{"row":1,"column":4},"end_location":{"row":1,"column":6}},
            {"code":"F401","message":"Bad coordinate","location":{"row":1,"column":99},"end_location":{"row":1,"column":99}}
        ]"#).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(
            source.byte_slice(issues[0].range.clone()).to_string(),
            "e\u{301} "
        );
        assert_eq!(issues[0].severity, Severity::Error);
        assert_eq!(issues[0].source.as_deref(), Some("ruff"));
        assert_eq!(
            position(&source, Location { row: 2, column: 1 }, true),
            Some((1, source.byte_len()))
        );
        assert!(findings(&source, b"broken JSON").is_none());
    }
}
