//! Infer visual indentation guides without changing line contents or positions.
use crate::{
    document::Document,
    workspace::{DocumentId, PaneId, display_width},
};
use std::{
    ops::Range,
    time::{Duration, Instant},
};

const GUIDE_QUIET: Duration = Duration::from_millis(120);

type Guide = (usize, Range<usize>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct GuideOwner {
    pub pane: PaneId,
    pub document: DocumentId,
    pub revision: u64,
}

/// The bright guide gets its own quiet period; caret and ordinary guides are
/// painted from the live view on every frame. Ranges here use document rows.
#[derive(Default)]
pub(super) struct ActiveGuide {
    current: Option<CurrentGuide>,
    seen: bool,
}

struct CurrentGuide {
    owner: GuideOwner,
    shown: Option<Guide>,
    pending: Option<(Option<Guide>, Instant)>,
}

impl ActiveGuide {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.current.as_ref()?.pending.as_ref().map(|(_, due)| *due)
    }

    pub(super) fn finish_frame(&mut self) {
        if !std::mem::take(&mut self.seen) {
            self.current = None;
        }
    }

    pub(super) fn observe(
        &mut self,
        owner: GuideOwner,
        target: Option<Guide>,
        now: Instant,
    ) -> Option<Guide> {
        self.seen = true;
        if let Some(current) = &mut self.current
            && current.owner == owner
        {
            if same_guide(&current.shown, &target) {
                current.shown = target;
                current.pending = None;
            } else if let Some((pending, due)) = &mut current.pending
                && same_guide(pending, &target)
            {
                if now >= *due {
                    current.shown = target;
                    current.pending = None;
                } else {
                    *pending = target;
                }
            } else {
                current.pending = Some((target, now + GUIDE_QUIET));
            }
            return current.shown.clone();
        }
        self.current = Some(CurrentGuide {
            owner,
            shown: target.clone(),
            pending: None,
        });
        target
    }
}

fn same_guide(a: &Option<Guide>, b: &Option<Guide>) -> bool {
    match (a, b) {
        // Viewport clipping can trim the same block differently after scrolling.
        (Some((x, a)), Some((y, b))) => x == y && a.start < b.end && b.start < a.end,
        (None, None) => true,
        _ => false,
    }
}

/// Limit searches beyond the viewport so a long run of blank lines cannot
/// make a draw scan the entire document.
const CONTEXT_LINES: usize = 64;

fn indentation(document: &Document, line: usize) -> (usize, bool) {
    let mut columns = 0;
    for byte in document.line_bytes(line) {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += display_width("\t", columns),
            _ => return (columns, false),
        }
    }
    (columns, true)
}

/// For a blank run, extend only the indentation shared by the text on both
/// sides. Explicit whitespace can show guides even without this context.
pub(super) fn depths(document: &Document, top: usize, height: usize) -> Vec<usize> {
    let count = document.line_count();
    let end = top.saturating_add(height).min(count);
    let mut visible: Vec<_> = (top..end).map(|line| indentation(document, line)).collect();
    let mut row = 0;
    while row < visible.len() {
        if !visible[row].1 {
            row += 1;
            continue;
        }
        let start = row;
        while row < visible.len() && visible[row].1 {
            row += 1;
        }
        let above = if start > 0 {
            Some(visible[start - 1].0)
        } else {
            nearby_depth(document, (top.saturating_sub(CONTEXT_LINES)..top).rev())
        };
        if let Some(above) = above.filter(|depth| *depth > 0) {
            let below = visible.get(row).map(|(depth, _)| *depth).or_else(|| {
                nearby_depth(document, end..end.saturating_add(CONTEXT_LINES).min(count))
            });
            if let Some(below) = below {
                for (depth, _) in &mut visible[start..row] {
                    *depth = (*depth).max(above.min(below));
                }
            }
        }
    }
    visible.into_iter().map(|(depth, _)| depth).collect()
}

/// Highlight the deepest complete indent on the cursor row, but only in the
/// contiguous region that reaches that level. A dedent separates two regions.
pub(super) fn active_guide(depths: &[usize], row: usize, unit: usize) -> Option<Guide> {
    let level = depths.get(row)? / unit * unit;
    if level == 0 {
        return None;
    }
    let before = depths[..row]
        .iter()
        .rev()
        .take_while(|&&depth| depth >= level)
        .count();
    let after = depths[row + 1..]
        .iter()
        .take_while(|&&depth| depth >= level)
        .count();
    Some((level - unit, row - before..row + 1 + after))
}

fn nearby_depth(document: &Document, rows: impl Iterator<Item = usize>) -> Option<usize> {
    rows.map(|line| indentation(document, line))
        .find_map(|(depth, blank)| (!blank).then_some(depth))
}
