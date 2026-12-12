use crate::document::is_web_url;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    pub staged: bool,
    pub here: bool,
    pub tree: bool,
    pub columns: DiffColumns,
}

impl GitDiffOptions {
    pub(super) fn new(all: bool) -> Self {
        Self {
            all,
            staged: false,
            here: false,
            tree: all,
            columns: DiffColumns::Auto,
        }
    }

    pub(super) fn parse(all: bool, flags: &str) -> Result<Self, String> {
        let mut options = Self::new(all);
        let mut tree = None;
        for flag in flags.split_whitespace() {
            match flag {
                "--here" => options.here = true,
                "--staged" if all => options.staged = true,
                "--tree" | "--no-tree" if tree.is_none() => tree = Some(flag == "--tree"),
                "--unified" | "--side-by-side" if options.columns == DiffColumns::Auto => {
                    options.columns = if flag == "--unified" {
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
        options.tree = tree.unwrap_or(options.tree);
        Ok(options)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneCommand {
    Write(PathBuf),
    CompareDisk,
    Recreate,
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
    SwapQuickfix,
    CycleQuickfix {
        newer: bool,
    },
    Coverage(crate::workspace::CoverageCommand),
    Nest(NestCommand),
    Pi(PiCommand),
    Explorer {
        left: bool,
    },
    ContextExplorer {
        left: bool,
    },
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
    Edit(u64),
    Cancel(u64),
    Branches,
    Fork,
    ForkCancel,
    ForkRetry,
    ForkQuote,
    Annotate { fork: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PiCommand {
    Open(Option<String>),
    Prompt,
    Commands,
    Sessions,
    SessionInfo,
    Name(String),
    Rename,
    New,
    Model,
    CycleModel,
    Thinking,
    CycleThinking,
    Tools,
    ToggleThinking,
    Find,
    Question,
    Queue,
    Abort,
    Compact(String),
    Close,
    Annotate,
    Stash,
    PasteImage,
    ChooseImage,
    AttachImage(PathBuf),
    History(PiHistoryAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PiHistoryAction {
    Open,
    Older,
    Newer,
    Live,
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
            "w" | "write" if !arg.is_empty() => return Some(Self::Write(arg.into())),
            "compare" if arg.is_empty() => return Some(Self::CompareDisk),
            "recreate" if arg.is_empty() => return Some(Self::Recreate),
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
            "qswap" if arg.is_empty() => return Some(Self::SwapQuickfix),
            "qolder" | "qnewer" if arg.is_empty() => {
                return Some(Self::CycleQuickfix {
                    newer: name == "qnewer",
                });
            }
            "coverage" => {
                use crate::workspace::CoverageCommand;
                return Some(Self::Coverage(match arg {
                    "" => CoverageCommand::File,
                    "quickfix" => CoverageCommand::Quickfix,
                    "previous" => CoverageCommand::Previous,
                    "status" => CoverageCommand::Status,
                    "show" => CoverageCommand::ToggleShading,
                    "stop" => CoverageCommand::Stop,
                    "menu" => CoverageCommand::Menu,
                    "files" => CoverageCommand::Files,
                    "exclude" => CoverageCommand::Exclude,
                    "pause" => CoverageCommand::Pause,
                    "refresh" => CoverageCommand::Refresh,
                    _ => return None,
                }));
            }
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
            "nestbranches" if arg.is_empty() => return Some(Self::Nest(NestCommand::Branches)),
            "nestfork" if arg.is_empty() => return Some(Self::Nest(NestCommand::Fork)),
            "nestforkcancel" if arg.is_empty() => return Some(Self::Nest(NestCommand::ForkCancel)),
            "nestforkretry" if arg.is_empty() => return Some(Self::Nest(NestCommand::ForkRetry)),
            "nestforkquote" if arg.is_empty() => return Some(Self::Nest(NestCommand::ForkQuote)),
            "nestedit" | "nestcancel" => {
                return arg.parse().ok().map(|number| {
                    Self::Nest(if name == "nestedit" {
                        NestCommand::Edit(number)
                    } else {
                        NestCommand::Cancel(number)
                    })
                });
            }
            "pi" => {
                return Some(Self::Pi(PiCommand::Open(
                    (!arg.is_empty()).then(|| arg.into()),
                )));
            }
            "piprompt" if arg.is_empty() => return Some(Self::Pi(PiCommand::Prompt)),
            "picommands" if arg.is_empty() => return Some(Self::Pi(PiCommand::Commands)),
            "piqueue" if arg.is_empty() => return Some(Self::Pi(PiCommand::Queue)),
            "pihistory" => {
                let action = match arg {
                    "" => PiHistoryAction::Open,
                    "older" => PiHistoryAction::Older,
                    "newer" => PiHistoryAction::Newer,
                    "live" => PiHistoryAction::Live,
                    _ => return None,
                };
                return Some(Self::Pi(PiCommand::History(action)));
            }
            "pistash" if arg.is_empty() => return Some(Self::Pi(PiCommand::Stash)),
            "pipaste" if arg.is_empty() => return Some(Self::Pi(PiCommand::PasteImage)),
            "piattach" if arg.is_empty() => return Some(Self::Pi(PiCommand::ChooseImage)),
            "piattach" => return Some(Self::Pi(PiCommand::AttachImage(arg.into()))),
            "pimodel" if arg.is_empty() => return Some(Self::Pi(PiCommand::Model)),
            "pimodelnext" if arg.is_empty() => return Some(Self::Pi(PiCommand::CycleModel)),
            "pithinking" if arg.is_empty() => return Some(Self::Pi(PiCommand::Thinking)),
            "pithinkingnext" if arg.is_empty() => return Some(Self::Pi(PiCommand::CycleThinking)),
            "pinew" if arg.is_empty() => return Some(Self::Pi(PiCommand::New)),
            "pitools" if arg.is_empty() => return Some(Self::Pi(PiCommand::Tools)),
            "pithinkingview" if arg.is_empty() => return Some(Self::Pi(PiCommand::ToggleThinking)),
            "pifind" if arg.is_empty() => return Some(Self::Pi(PiCommand::Find)),
            "pisessions" | "pisession" if arg.is_empty() => {
                return Some(Self::Pi(PiCommand::Sessions));
            }
            "piname" => return Some(Self::Pi(PiCommand::Name(arg.into()))),
            "piabort" if arg.is_empty() => return Some(Self::Pi(PiCommand::Abort)),
            "picompact" => return Some(Self::Pi(PiCommand::Compact(arg.into()))),
            "piclose" if arg.is_empty() => return Some(Self::Pi(PiCommand::Close)),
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
