//! A small, deterministic indentation heuristic for opened text.
#[derive(Clone, Copy)]
pub(super) enum Indentation {
    Tabs,
    Spaces(usize),
}

impl Indentation {
    pub(super) fn detect(text: &str) -> Option<Self> {
        let mut tabs = 0;
        let mut spaces = 0;
        let mut votes = [0; 9];
        let mut previous = 0usize;
        for line in text.lines().take(1_000) {
            let body = line.trim_start_matches([' ', '\t']);
            if body.is_empty() {
                continue;
            }
            let leading = &line[..line.len() - body.len()];
            if leading.starts_with('\t') {
                tabs += 1;
                previous = 0;
            } else if !leading.contains('\t') {
                let depth = leading.len();
                spaces += usize::from(depth != 0);
                let delta = depth.abs_diff(previous);
                if (2..votes.len()).contains(&delta) {
                    votes[delta] += 1;
                }
                previous = depth;
            }
        }
        if tabs > spaces {
            return Some(Self::Tabs);
        }
        let mut width = 2;
        for candidate in 3..votes.len() {
            if votes[candidate] > votes[width] {
                width = candidate;
            }
        }
        (votes[width] > 0).then_some(Self::Spaces(width))
    }

    pub(super) fn unit(self) -> &'static str {
        match self {
            Self::Tabs => "\t",
            Self::Spaces(width) => &"        "[..width],
        }
    }
}
