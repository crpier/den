//! Collect the same viewable hunks as the pane without loading document buffers.
use super::{
    Comparison, ComparisonError, DIFF_TIMEOUT, DiffHunk, DiffRequest, DiffStage, Hunks,
    PatchResult, ReviewSpec, repository_root, revisions,
};
use crop::Rope;
use std::{
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::task::JoinSet;

const PARALLEL_FILES: usize = 4;
const MAX_REVIEW_ROWS: usize = 300_000;
const MAX_REVIEW_TEXT: usize = 32 * 1024 * 1024;

type ReviewFiles = BTreeMap<PathBuf, Vec<Arc<DiffHunk>>>;

pub(crate) async fn review_files(
    start: PathBuf,
    spec: ReviewSpec,
    buffers: BTreeMap<PathBuf, Rope>,
) -> Result<(PathBuf, ReviewSpec, ReviewFiles), String> {
    tokio::time::timeout(DIFF_TIMEOUT, scan(start, spec, buffers))
        .await
        .unwrap_or_else(|_| Err("Git review scan timed out".into()))
}

async fn scan(
    start: PathBuf,
    spec: ReviewSpec,
    buffers: BTreeMap<PathBuf, Rope>,
) -> Result<(PathBuf, ReviewSpec, ReviewFiles), String> {
    let root = repository_root(&start).await?;
    let (spec, files) = if spec == ReviewSpec::Unstaged {
        let request = DiffRequest {
            serial: 0,
            start,
            path: None,
            tree: true,
            first_changed: false,
            rename_from: None,
            stage: DiffStage::Ours,
            spec: ReviewSpec::Unstaged,
            read_only: true,
            buffers,
        };
        let (changes, renames) = request.working_changes(&root, true).await?;
        let request = Arc::new(request);
        let files = collect(changes.into_iter(), |(path, change)| {
            let request = Arc::clone(&request);
            let root = root.clone();
            let rename_from = renames.get(&path).cloned();
            async move {
                let live = request.buffers.get(&path).cloned();
                let mut file = Comparison::working(&path, live.is_some());
                let hunks = request
                    .working_hunks(&root, &mut file, live, rename_from.as_deref(), Some(change))
                    .await;
                (path, hunks)
            }
        })
        .await?;
        (spec, files)
    } else {
        let (spec, entries) = revisions::entries(&root, &spec, None).await?;
        let files = collect(entries.into_iter(), |(path, entry)| {
            let root = root.clone();
            async move { (path, entry.hunks(&root).await) }
        })
        .await?;
        (spec, files)
    };
    Ok((root, spec, files))
}

async fn collect<T, F>(
    mut entries: impl Iterator<Item = T>,
    mut compare: impl FnMut(T) -> F,
) -> Result<ReviewFiles, String>
where
    F: Future<Output = (PathBuf, PatchResult<Hunks>)> + Send + 'static,
{
    let mut budget = ReviewBudget {
        rows: MAX_REVIEW_ROWS,
        bytes: MAX_REVIEW_TEXT,
    };
    let mut files = BTreeMap::new();
    // Dropping the set on timeout or over-budget aborts in-flight comparisons.
    let mut jobs = JoinSet::new();
    loop {
        while jobs.len() < PARALLEL_FILES {
            let Some(entry) = entries.next() else { break };
            jobs.spawn(compare(entry));
        }
        let Some(result) = jobs.join_next().await else {
            break;
        };
        let (path, hunks) = result.map_err(|error| error.to_string())?;
        match hunks {
            Ok(hunks) if !hunks.is_empty() => {
                budget.consume(&hunks)?;
                files.insert(path, hunks);
            }
            Ok(_) | Err(ComparisonError::Unviewable(_)) => {}
            Err(ComparisonError::Failed(error)) => return Err(file_error(&path, &error)),
        }
    }
    Ok(files)
}

pub(super) fn file_error(path: &Path, error: &str) -> String {
    format!("Cannot scan Git review for {}: {error}", path.display())
}

struct ReviewBudget {
    rows: usize,
    bytes: usize,
}

impl ReviewBudget {
    fn consume(&mut self, hunks: &[Arc<DiffHunk>]) -> Result<(), String> {
        let exceeded = || "Git review is too large; choose a smaller comparison".to_owned();
        for hunk in hunks {
            self.rows = self
                .rows
                .checked_sub(
                    1 + hunk.old.len() + hunk.new.len() + hunk.before.len() + hunk.after.len(),
                )
                .ok_or_else(exceeded)?;
            let text = hunk.header.len()
                + hunk
                    .old
                    .iter()
                    .chain(&hunk.new)
                    .map(|row| row.text.len())
                    .sum::<usize>()
                + hunk
                    .before
                    .iter()
                    .chain(&hunk.after)
                    .map(|row| row.text.len())
                    .sum::<usize>();
            self.bytes = self.bytes.checked_sub(text).ok_or_else(exceeded)?;
        }
        Ok(())
    }
}
