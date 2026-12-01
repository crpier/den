//! Manual formatting, using an immutable document snapshot and bounded subprocess I/O.
use super::{DocumentId, Effect, Mode, PaneId, Workspace, subprocess};
use crop::Rope;
use serde_json::Value;
use std::{
    ffi::OsStr,
    ops::Range,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};
use tokio::time::timeout;
use unicode_segmentation::UnicodeSegmentation;

const MAX_SOURCE: usize = 1024 * 1024;
const MAX_METADATA: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FormatOrigin(PaneId, DocumentId, u64);

#[derive(Clone, Copy)]
enum Formatter {
    Rustfmt,
    Ruff,
    Prettier,
}

impl Formatter {
    fn for_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "rs" => Some(Self::Rustfmt),
            "py" | "pyi" => Some(Self::Ruff),
            "js" | "jsx" | "ts" | "tsx" => Some(Self::Prettier),
            "html" if crate::angular::named_template(path) => Some(Self::Prettier),
            _ => None,
        }
    }
}

pub struct FormatRequest {
    formatter: Formatter,
    path: PathBuf,
    text: Rope,
    newline: &'static str,
}

pub struct FormatResponse(Result<Option<Formatted>, String>);

struct Formatted {
    range: Range<usize>,
    replacement: String,
    text: Rope,
}

impl FormatRequest {
    pub async fn run(self) -> FormatResponse {
        let result = timeout(Duration::from_secs(5), self.format()).await;
        FormatResponse(match result {
            Ok(result) => result,
            Err(_) => Err("timed out".into()),
        })
    }

    async fn format(self) -> Result<Option<Formatted>, String> {
        let parent = self.path.parent().unwrap_or(Path::new("."));
        let original = self.text.to_string();
        let output = match self.formatter {
            Formatter::Rustfmt => {
                let edition = edition_for(parent).await?;
                run_format(
                    "rustfmt",
                    &["--emit", "stdout", "--edition", &edition],
                    parent,
                    &original,
                )
                .await?
            }
            Formatter::Ruff => format_python(parent, &self.path, &original).await?,
            Formatter::Prettier => {
                run_format(
                    "prettier",
                    &[OsStr::new("--stdin-filepath"), self.path.as_os_str()],
                    parent,
                    &original,
                )
                .await?
            }
        };
        let normalized = restore_newlines(output, original.ends_with('\n'), self.newline);
        if normalized.len() > MAX_SOURCE {
            return Err("formatted buffer exceeds 1 MiB".into());
        }
        Ok(change(&original, normalized))
    }
}

async fn format_python(parent: &Path, path: &Path, original: &str) -> Result<String, String> {
    let fix = ["check", "--fix", "--no-unsafe-fixes", "--exit-zero"];
    let mut imports = fix.to_vec();
    imports.push("--select=I001");
    let mut source = original.to_owned();
    // None of the intermediate outputs reach the buffer if a later stage fails.
    for stage in [&fix[..], &imports, &["format"]] {
        let args: Vec<_> = stage
            .iter()
            .map(OsStr::new)
            .chain([
                OsStr::new("--no-cache"),
                OsStr::new("--stdin-filename"),
                path.as_os_str(),
                OsStr::new("-"),
            ])
            .collect();
        if stage.first() == Some(&"check") {
            // A safe fix can legitimately remove the entire input (e.g. an unused import).
            source = formatted_stdout("ruff", &args, parent, &source).await?;
        } else {
            source = run_format("ruff", &args, parent, &source).await?;
        }
    }
    Ok(source)
}

async fn run_format(
    tool: &str,
    args: &[impl AsRef<OsStr>],
    parent: &Path,
    source: &str,
) -> Result<String, String> {
    let formatted = formatted_stdout(tool, args, parent, source).await?;
    if formatted.trim().is_empty() && !source.trim().is_empty() {
        return Err(format!("{tool} returned no source text"));
    }
    Ok(formatted)
}

async fn formatted_stdout(
    tool: &str,
    args: &[impl AsRef<OsStr>],
    parent: &Path,
    source: &str,
) -> Result<String, String> {
    let output = subprocess::run(tool, args, parent, Some(source.as_bytes()), MAX_SOURCE).await?;
    if !output.status.success() {
        return Err(failure(tool, output.status, &output.stderr));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{tool} returned non-UTF-8 text"))
}

// Cargo resolves inherited workspace editions and avoids guessing from arbitrary
// TOML text. Standalone files use the configured Neovim formatter's 2021 default.
async fn edition_for(directory: &Path) -> Result<String, String> {
    let dir = directory.to_owned();
    let manifest = tokio::task::spawn_blocking(move || {
        dir.ancestors().find_map(|path| {
            let manifest = path.join("Cargo.toml");
            manifest.is_file().then_some(manifest)
        })
    })
    .await
    .map_err(|error| error.to_string())?;
    let Some(manifest) = manifest else {
        return Ok("2021".into());
    };
    let output = subprocess::run(
        "cargo",
        &[
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ],
        directory,
        None,
        MAX_METADATA,
    )
    .await?;
    if !output.status.success() {
        return Err(failure("cargo metadata", output.status, &output.stderr));
    }
    let value: Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "invalid Cargo metadata")?;
    select_edition(&value, &manifest)
        .map(str::to_owned)
        .ok_or_else(|| "cannot determine Rust package edition".into())
}

fn select_edition<'a>(value: &'a Value, manifest: &Path) -> Option<&'a str> {
    let manifest = manifest.to_str()?;
    let package = value["packages"]
        .as_array()?
        .iter()
        .find(|entry| entry["manifest_path"] == manifest)?;
    package["edition"]
        .as_str()
        .filter(|edition| matches!(*edition, "2015" | "2018" | "2021" | "2024"))
}

fn failure(tool: &str, status: ExitStatus, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    stderr
        .lines()
        .find(|line| line.starts_with("error"))
        .or_else(|| stderr.lines().find(|line| !line.trim().is_empty()))
        .map_or_else(
            || format!("{tool} exited with {status}"),
            |line| format!("{tool}: {}", line.chars().take(160).collect::<String>()),
        )
}

fn restore_newlines(text: String, final_newline: bool, newline: &str) -> String {
    let mut text = text.replace("\r\n", "\n");
    if final_newline {
        if !text.ends_with('\n') {
            text.push('\n');
        }
    } else {
        text.truncate(text.trim_end_matches('\n').len());
    }
    text.replace('\n', newline)
}

fn change(original: &str, normalized: String) -> Option<Formatted> {
    if original == normalized {
        return None;
    }
    let start: usize = original
        .graphemes(true)
        .zip(normalized.graphemes(true))
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len())
        .sum();
    let suffix: usize = original[start..]
        .graphemes(true)
        .rev()
        .zip(normalized[start..].graphemes(true).rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len())
        .sum();
    Some(Formatted {
        range: start..original.len() - suffix,
        replacement: normalized[start..normalized.len() - suffix].into(),
        text: Rope::from(normalized.as_str()),
    })
}

impl Workspace {
    fn format_origin(&self) -> FormatOrigin {
        FormatOrigin(
            self.active_pane(),
            self.active_document_id(),
            self.document.revision(),
        )
    }

    pub(super) fn request_format(&mut self) -> Option<Effect> {
        if self.formatting.is_some() {
            self.message = "Formatting is already in progress".into();
            return None;
        }
        let Some((path, formatter)) = self
            .document
            .path()
            .and_then(|path| Some((path, Formatter::for_path(path)?)))
        else {
            self.message = "No formatter for this buffer's file type".into();
            return None;
        };
        if self.document.len() > MAX_SOURCE {
            self.message = "Buffer is too large to format (1 MiB limit)".into();
            return None;
        }
        let request = FormatRequest {
            formatter,
            path: path.to_owned(),
            text: self.document.snapshot(),
            newline: self.document.newline(),
        };
        self.formatting = Some(self.format_origin());
        Some(Effect::Format(request))
    }

    pub fn finish_format(&mut self, response: FormatResponse) {
        if self.formatting.take() != Some(self.format_origin())
            || self.modal.mode() != Mode::Normal
            || self.prompt.is_some()
            || self.picker.is_some()
            || self.history_selection.is_some()
            || self.active_report().is_some()
        {
            self.message = "Formatting canceled (editing context changed)".into();
            return;
        }
        match response.0 {
            Ok(Some(formatted)) => {
                self.modal.cancel_pending();
                let cursor = self.view.cursor;
                let after = if cursor <= formatted.range.start {
                    cursor
                } else if cursor >= formatted.range.end {
                    cursor - formatted.range.len() + formatted.replacement.len()
                } else {
                    let line = self.cursor_line();
                    let column = cursor - self.document.line_start(line);
                    if line >= formatted.text.line_len() {
                        formatted.text.byte_len()
                    } else {
                        let mut offset = 0;
                        for grapheme in formatted.text.line(line).graphemes() {
                            let next = offset + grapheme.len();
                            if next > column {
                                break;
                            }
                            offset = next;
                        }
                        formatted.text.byte_of_line(line) + offset
                    }
                };
                self.edit(formatted.range, formatted.replacement, after);
            }
            Ok(None) => self.message = "Already formatted".into(),
            Err(error) => self.message = format!("Formatting failed: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn angular_template_uses_prettier_without_claiming_plain_html() {
        assert!(matches!(
            Formatter::for_path(Path::new("src/app.component.html")),
            Some(Formatter::Prettier)
        ));
        assert!(Formatter::for_path(Path::new("index.html")).is_none());
    }

    #[test]
    fn formatter_keeps_crlf_and_final_newline_presence() {
        assert_eq!(restore_newlines("x\ny\n".into(), false, "\r\n"), "x\r\ny");
        assert_eq!(
            restore_newlines("x\r\ny".into(), true, "\r\n"),
            "x\r\ny\r\n"
        );
    }

    #[test]
    fn formatter_replacement_does_not_split_combining_sequences() {
        let original = "a e\u{301} z";
        let expected = "a e\u{300} z";
        let change = change(original, expected.into()).unwrap();
        assert_eq!(change.range, 2..5);
        assert_eq!(change.replacement, "e\u{300}");
    }

    #[test]
    fn formatter_chooses_the_member_edition_not_another_packages() {
        let metadata = json!({"packages": [
            {"manifest_path":"/crate/Cargo.toml", "edition":"2018"},
            {"manifest_path":"/crate/member/Cargo.toml", "edition":"2024"}
        ]});
        assert_eq!(
            select_edition(&metadata, Path::new("/crate/member/Cargo.toml")),
            Some("2024")
        );
        assert_eq!(
            select_edition(&metadata, Path::new("/elsewhere/Cargo.toml")),
            None
        );
    }
}
