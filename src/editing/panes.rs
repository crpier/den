use crate::document::is_web_url;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Rows,
    Columns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Down,
    Up,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffColumns {
    #[default]
    Auto,
    Unified,
    SideBySide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GitDiffOptions {
    pub all: bool,
    pub here: bool,
    pub tree: bool,
    pub columns: DiffColumns,
}

impl GitDiffOptions {
    pub(super) fn parse(all: bool, flags: &str) -> Result<Self, String> {
        let mut here = false;
        let mut tree = None;
        let mut columns = DiffColumns::Auto;
        for flag in flags.split_whitespace() {
            match flag {
                "--here" => here = true,
                "--tree" | "--no-tree" if tree.is_none() => tree = Some(flag == "--tree"),
                "--unified" | "--side-by-side" if columns == DiffColumns::Auto => {
                    columns = if flag == "--unified" {
                        DiffColumns::Unified
                    } else {
                        DiffColumns::SideBySide
                    };
                }
                "--tree" | "--no-tree" | "--unified" | "--side-by-side" => {
                    return Err(format!("Conflicting Git diff option: {flag}"));
                }
                _ => return Err(format!("Unknown Git diff option: {flag}")),
            }
        }
        Ok(Self {
            all,
            here,
            tree: tree.unwrap_or(all),
            columns,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneCommand {
    RejectedCount,
    Split(Axis),
    Open {
        path: Option<PathBuf>,
        split: Option<Axis>,
    },
    OpenWeb {
        url: String,
        split: Option<Axis>,
    },
    Focus(Direction, usize),
    Cycle {
        backward: bool,
        number: Option<usize>,
    },
    Edge {
        last: bool,
    },
    MoveToEdge(Direction),
    Previous,
    SwitchDocument {
        backward: bool,
        count: usize,
    },
    AlternateDocument,
    ToggleRenderedMarkdown,
    Nest(NestCommand),
    Explorer {
        left: bool,
    },
    ContextExplorer,
    FollowFile {
        with_line: bool,
        count: usize,
    },
    GitDiff(GitDiffOptions),
    RefreshDiffList,
    DiffStage(DiffStage),
    NewTab(Option<PathBuf>),
    SwitchTab {
        backward: bool,
        count: Option<usize>,
    },
    CloseTab,
    Close,
    Only,
    Equalize,
    Resize {
        axis: Axis,
        grow: bool,
        count: usize,
    },
    SetSize {
        axis: Axis,
        size: Option<usize>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NestCommand {
    Sessions,
    Attach(u64),
    Create(Option<PathBuf>),
    Prompt,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffStage {
    Base,
    #[default]
    Ours,
    Theirs,
}

impl DiffStage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Base => "Base",
            Self::Ours => "Ours",
            Self::Theirs => "Theirs",
        }
    }
}

impl PaneCommand {
    pub(super) fn from_prompt(prompt: &str) -> Option<Self> {
        let (name, arg) = prompt
            .split_once(char::is_whitespace)
            .unwrap_or((prompt, ""));
        let arg = arg.trim();
        let axis = match name {
            "sp" | "split" | "new" => Some(Axis::Rows),
            "vs" | "vsplit" | "vnew" => Some(Axis::Columns),
            "e" | "edit" if !arg.is_empty() => None,
            "bn" | "bnext" if arg.is_empty() => {
                return Some(Self::SwitchDocument {
                    backward: false,
                    count: 1,
                });
            }
            "bp" | "bprevious" if arg.is_empty() => {
                return Some(Self::SwitchDocument {
                    backward: true,
                    count: 1,
                });
            }
            "tabnew" | "tabedit" => {
                return Some(Self::NewTab((!arg.is_empty()).then(|| arg.into())));
            }
            "tabclose" if arg.is_empty() => return Some(Self::CloseTab),
            "render" if arg.is_empty() => return Some(Self::ToggleRenderedMarkdown),
            "nest" if arg.is_empty() => return Some(Self::Nest(NestCommand::Sessions)),
            "nest" => {
                return arg
                    .parse()
                    .ok()
                    .map(|id| Self::Nest(NestCommand::Attach(id)));
            }
            "nestnew" => {
                return Some(Self::Nest(NestCommand::Create(
                    (!arg.is_empty()).then(|| arg.into()),
                )));
            }
            "nestprompt" if arg.is_empty() => return Some(Self::Nest(NestCommand::Prompt)),
            "gitdiffrefresh" if arg.is_empty() => return Some(Self::RefreshDiffList),
            "diffbase" if arg.is_empty() => return Some(Self::DiffStage(DiffStage::Base)),
            "diffours" if arg.is_empty() => return Some(Self::DiffStage(DiffStage::Ours)),
            "difftheirs" if arg.is_empty() => return Some(Self::DiffStage(DiffStage::Theirs)),
            "explore" | "exploreleft" if arg.is_empty() => {
                return Some(Self::Explorer {
                    left: name == "exploreleft",
                });
            }
            "clo" | "close" | "close!" if arg.is_empty() => return Some(Self::Close),
            "on" | "only" | "only!" if arg.is_empty() => return Some(Self::Only),
            _ => return None,
        };
        if is_web_url(arg) {
            Some(Self::OpenWeb {
                url: arg.into(),
                split: axis,
            })
        } else if !arg.is_empty() || matches!(name, "new" | "vnew") {
            Some(Self::Open {
                path: (!arg.is_empty()).then(|| arg.into()),
                split: axis,
            })
        } else {
            axis.map(Self::Split)
        }
    }
}
