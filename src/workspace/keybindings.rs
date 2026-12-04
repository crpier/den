//! Catalog for discovery; commands still go through the modal dispatcher.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    File,
    Explorer,
    GitDiff,
    Terminal,
    Picker,
    Search,
    Prompt,
    Keymaps,
    SearchResults,
    LiveGrep,
    Bookmarks,
    Quickfix,
    QuickfixWindow,
    Branches,
    Projects,
    MarkdownHeadings,
}

impl Context {
    pub fn label(self) -> &'static str {
        match self {
            Self::File => "File buffer",
            Self::Explorer => "Project explorer",
            Self::GitDiff => "Git diff",
            Self::Terminal => "Terminal buffer",
            Self::Picker => "Picker",
            Self::Search => "Local search",
            Self::Prompt => "Command prompt",
            Self::Keymaps => "Keymaps",
            Self::SearchResults => "Search results",
            Self::LiveGrep => "Live grep",
            Self::Bookmarks => "Bookmarks",
            Self::Quickfix => "Quickfix",
            Self::QuickfixWindow => "Quickfix window",
            Self::Branches => "Local branches",
            Self::Projects => "Projects",
            Self::MarkdownHeadings => "Markdown headings",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Scope {
    pub(super) context: Context,
    pub(super) shell_focus: bool,
    pub(super) file_references: bool,
    pub(super) markdown_outline: bool,
    pub(super) language: Option<&'static str>,
}

impl Scope {
    pub(super) fn new(context: Context) -> Self {
        Self {
            context,
            shell_focus: true,
            file_references: false,
            markdown_outline: false,
            language: None,
        }
    }

    fn includes(self, binding: &Keymap) -> bool {
        use Context::*;
        let context = self.context;
        if binding.language.is_some() && binding.language != self.language {
            return false;
        }
        if binding.context == Terminal
            && binding.mode == "t"
            && !self.shell_focus
            && matches!(binding.mapping, "Ctrl-h" | "Ctrl-j" | "Ctrl-k" | "Ctrl-l")
        {
            return false;
        }
        match binding.context {
            Picker
                if matches!(
                    context,
                    Picker
                        | Keymaps
                        | SearchResults
                        | LiveGrep
                        | Bookmarks
                        | Quickfix
                        | Branches
                        | Projects
                        | MarkdownHeadings
                ) =>
            {
                match binding.mapping {
                    "Enter" => context != Keymaps,
                    "Ctrl-s" | "Ctrl-v" | "Tab" => {
                        !matches!(context, Keymaps | Branches | Projects | MarkdownHeadings)
                    }
                    "Ctrl-q" => !matches!(
                        context,
                        Keymaps | Branches | Projects | Quickfix | MarkdownHeadings
                    ),
                    "Ctrl-t" => context != LiveGrep,
                    "Ctrl-r" if binding.mode == "i" => context != LiveGrep,
                    _ => true,
                }
            }
            File if matches!(binding.mapping, "gf" | "gF") => self.file_references,
            File if matches!(binding.mapping, "sh" | "]]" | "[[" | "]{1–6}" | "[{1–6}") => {
                self.markdown_outline
            }
            File if matches!(binding.mapping, "j" | "k" | "Down Arrow" | "Up Arrow")
                && binding.mode == "nv" =>
            {
                context == File
            }
            File => matches!(context, File | Explorer),
            _ => binding.context == context,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Keymap {
    pub context: Context,
    pub mode: &'static str,
    pub mapping: &'static str,
    pub alias: &'static str,
    pub description: &'static str,
    language: Option<&'static str>,
}

// Each group shares availability. Explicit aliases keep the canonical key
// separate from the display label and searchable even on its alias's row.
struct Group {
    contexts: &'static [Context],
    mode: &'static str,
    language: Option<&'static str>,
    rows: &'static [(&'static str, &'static str, &'static str)],
}

macro_rules! group {
    ([$($context:ident),+] $mode:literal $(@ $language:literal)?; $($key:literal $(=> $alias:literal)? : $description:literal),+ $(,)?) => {
        Group {
            contexts: &[$(Context::$context),+], mode: $mode,
            language: group!(@language $($language)?),
            rows: &[$(($key, group!(@alias $($alias)?), $description)),+],
        }
    };
    (@alias $alias:literal) => { $alias };
    (@alias) => { "" };
    (@language $language:literal) => { Some($language) };
    (@language) => { None };
}

const GROUPS: &[Group] = &[
    group!([File, Terminal, Picker, Search, Prompt] "nv";
        "h": "Move left", "Left Arrow" => "h": "Move left",
        "l": "Move right", "Right Arrow" => "l": "Move right",
        "w": "Next word", "W": "Next WORD", "b": "Previous word", "B": "Previous WORD",
        "e": "End of word", "E": "End of WORD", "ge": "Previous word end", "gE": "Previous WORD end",
        "0": "Start of line", "Home" => "0": "Start of line", "^": "First nonblank",
        "$": "End of line", "End" => "$": "End of line",
        "f": "Find character forward", "F": "Find character backward",
        "t": "Move before next character", "T": "Move after previous character",
        ";": "Repeat character find", ",": "Reverse character find",
        "v": "Toggle character selection", "V": "Toggle line selection",
        "Ctrl-v": "Toggle block selection", "gv": "Restore last selection",
    ),
    group!([File] "nv";
        "j": "Move down by display row when wrapped", "Down Arrow": "Move down one logical line",
        "k": "Move up by display row when wrapped", "Up Arrow": "Move up one logical line",
    ),
    group!([Explorer, Terminal] "nv";
        "j": "Move down", "Down Arrow" => "j": "Move down",
        "k": "Move up", "Up Arrow" => "k": "Move up",
    ),
    group!([File, Terminal] "nv";
        "gg": "First line", "G": "Last line or counted line", "H": "Top of window",
        "M": "Middle of window", "L": "Bottom of window", "%": "Matching bracket or percentage line",
        "{": "Previous paragraph", "}": "Next paragraph",
        "Ctrl-d": "Half-page down", "Ctrl-u": "Half-page up", "Ctrl-f": "Page down", "Ctrl-b": "Page up",
        "zt": "Scroll caret line to top", "zz": "Center caret line", "zb": "Scroll caret line to bottom",
        "/": "Search forward", "?": "Search backward", "n": "Repeat search", "N": "Reverse search",
        "*": "Find word forward", "#": "Find word backward",
    ),
    group!([File, Terminal, Picker, Search, Prompt] "n";
        "sk": "Find keymaps for this context", "q": "Start or stop macro recording",
        "@": "Play a macro", "@@": "Repeat last macro", "y": "Yank with a motion", "yy": "Yank a line", "Y" => "yy": "Yank a line",
    ),
    group!([File, Terminal, Picker, Search, Prompt] "nv";
        "\"": "Select a text register for the next operation",
        "\"a–\"z": "Use a named register; uppercase appends on write",
        "\"0 / \"- / \"1–\"9": "Use yank, small-delete, or numbered delete history registers",
        "\"_": "Use the black-hole register to discard text",
    ),
    group!([File, Terminal] "nv";
        "\"+y": "Yank to the system clipboard register",
    ),
    group!([File] "nv";
        "\"+d": "Delete and copy to the system clipboard register",
        "\"+c": "Change and copy to the system clipboard register",
    ),
    group!([File, Picker, Search, Prompt] "n";
        "i": "Insert at the caret", "a": "Insert after the caret", "I": "Insert at first nonblank", "A": "Insert at line end",
        "d": "Delete with a motion", "c": "Change with a motion", "dd": "Delete a line", "cc": "Change a line",
        "x": "Delete character", "Delete" => "x": "Delete character", "X": "Delete previous character", "r": "Replace a character",
        "D" => "d$": "Delete to line end", "C" => "c$": "Change to line end",
        "p": "Put after the caret", "P": "Put before the caret",
        "u": "Undo", "Ctrl-r": "Redo", ".": "Repeat last change",
    ),
    group!([File, Picker, Search, Prompt] "v";
        "d": "Delete selection", "c": "Change selection", "y": "Yank selection",
        "x" => "d": "Delete selection", "Delete" => "d": "Delete selection", "p": "Replace selection and save displaced text",
        "P": "Replace selection without changing the register", "o": "Swap selection ends",
    ),
    group!([Terminal] "v"; "y": "Yank selection", "o": "Swap selection ends"),
    group!([File, Terminal] "v"; "//": "Find next Exact match for selection", "Space y": "Copy selection to system clipboard"),
    group!([File] "v"; "Space na": "Add selection to the current Nest draft", "Space nf": "Fork the current Nest branch with this annotation"),
    group!([File] "v"; "Space pa": "Add selection to the Pi draft without sending"),
    group!([File, Terminal] "ov";
        "iw": "Inner word", "aw": "A word", "iW": "Inner WORD", "aW": "A WORD",
        "is": "Inner identifier part", "as": "An identifier part", "i_": "Inner line", "a_": "A line",
        "n": "Near end of line", "r": "Rest of paragraph",
    ),
    group!([File, Terminal] "n";
        "Esc": "Clear search highlight or cancel pending keys", "Ctrl-c" => "Esc": "Cancel pending keys",
        ":noh": "Hide search highlights", ":nohlsearch" => ":noh": "Hide search highlights",
        "Ctrl-o": "Older jump", "Ctrl-i": "Newer jump", ":nearback": "Jump to nearby older position",
        "sf": "Find Git files", "sF": "Find filesystem files", "stp": "Find Python files", "stP": "Find Python tests", "stl": "Find Lua files",
        "s Space": "Find open buffers", "so": "Find recent files", "sp": "Find projects",
        "s/": "Search project for literal text", "s?": "Search project for whole literal words", "sw": "Search project for word under caret", "sl": "Live project regex search", "sW": "Live project whole-word regex search",
        "sq": "Open quickfix", "[q": "Previous quickfix entry", "]q": "Next quickfix entry", "[Q": "First quickfix entry", "]Q": "Last quickfix entry",
        "sto": "Find saved project TODO tags", "sgc": "Find changed files", "sgb": "Find local branches",
        "mm": "Add project bookmark", "ma": "Visit bookmark 1", "ms": "Visit bookmark 2", "md": "Visit bookmark 3",
        "mf": "Visit bookmark 4", "mq": "Manage project bookmarks",
        "Space y": "Copy a motion to the system clipboard", "Space yy": "Copy a line to the system clipboard",
        "Space yf{char}": "Copy through the next occurrence of the character",
        "Space bd": "Close buffer", ":bd" => "Space bd": "Close buffer", ":bdelete" => ":bd": "Close buffer",
        "Ctrl-w h": "Focus left window", "Ctrl-h" => "Ctrl-w h": "Focus left window",
        "Ctrl-w j": "Focus lower window", "Ctrl-j" => "Ctrl-w j": "Focus lower window",
        "Ctrl-w k": "Focus upper window", "Ctrl-k" => "Ctrl-w k": "Focus upper window",
        "Ctrl-w l": "Focus right window", "Ctrl-l" => "Ctrl-w l": "Focus right window",
        "Ctrl-w s": "Split below", "Ctrl-w v": "Split right", "Ctrl-w w": "Focus next window", "Ctrl-w p": "Focus previous window",
        "Ctrl-w +": "Resize window taller", "Ctrl-w -": "Resize window shorter",
        "Ctrl-w >": "Resize window wider", "Ctrl-w <": "Resize window narrower",
        "Ctrl-w _": "Set window height (with count) or maximize height", "Ctrl-w |": "Set window width (with count) or maximize width",
        ":term": "Open shell buffer", ":terminal" => ":term": "Open shell buffer", "mg": "Open or resume project shell",
        "Ctrl-/": "Toggle bottom shell window", "Ctrl-_" => "Ctrl-/": "Toggle bottom shell window",
        "Space lg": "Open LazyGit in a terminal buffer", ":q": "Close window or quit", ":quit" => ":q": "Close window or quit",
        ":qa": "Quit all windows", ":qa!": "Quit all windows without saving",
        ":usage": "Show local usage totals", ":health": "Check available external tools", ":": "Open command prompt",
        "Q": "Close window or quit without saving", "ZQ" => "Q": "Close window or quit without saving",
        "]b": "Switch to next buffer", "[b": "Switch to previous buffer", "Ctrl-6": "Switch to this window's alternate buffer",
        ":bn" => "]b": "Switch to next buffer", ":bp" => "[b": "Switch to previous buffer", ":only": "Close other windows",
        "gt": "Switch to next tab (count selects tab)", "gT": "Switch to previous tab",
        "Space m": "Toggle saved Markdown rendering", ":render" => "Space m": "Toggle saved Markdown rendering",
        ":nest": "List Nest sessions; :nest ID attaches one",
        ":nestnew": "Start a Nest conversation in a Git checkout",
        ":nestprompt": "Open or focus the Nest prompt window",
        ":nestedit": "Withdraw Nest queue item N into the draft",
        ":nestcancel": "Cancel Nest queue item N before placement",
        "Space nb" => ":nestbranches": "Choose a branch in the attached Nest session",
        "Space nf" => ":nestfork": "Choose a boundary for a new Nest branch",
        ":nestforkcancel": "Cancel a pending Nest fork", ":nestforkretry": "Recover or retry a pending Nest fork",
        ":nestforkquote": "Recover an annotation from a canceled Nest fork",
        "Space pp": "Start Pi or focus its prompt",
        "Space pi": "Start editing the Pi draft",
        "Space pt": "Cycle collapsed calls, turn summaries, and expanded Pi tools",
        "Space pm": "Choose the model for the attached Pi session",
        "Space ps": "Find and resume a native Pi conversation",
        "Space pa": "Abort the active Pi turn",
        "Space pc": "Close an idle Pi session",
        ":pi" => "Space pp": "Start Pi or focus its prompt; :pi ID or :pi FILE resumes a saved session",
        ":piprompt" => "Space pi": "Start editing the Pi draft",
        ":pitools" => "Space pt": "Cycle Pi tool display (Enter toggles a fold)",
        ":pimodel" => "Space pm": "Choose the model for the attached Pi session",
        ":coverage": "Start fresh exploration for this file; :coverage quickfix uses the pinned file set; :coverage status summarizes it; :coverage stop ends it",
        ":pisessions" => "Space ps": "Find and resume a native Pi conversation",
        ":pisession" => ":pisessions": "Find and resume a native Pi conversation",
        ":piname": "Name or rename the attached idle Pi session: :piname NAME",
        ":piabort" => "Space pa": "Abort the active Pi turn",
        ":piclose" => "Space pc": "Close an idle Pi session",
        "Space e": "Open or focus explorer at the left edge of this tab", ":exploreleft" => "Space e": "Open or focus explorer on the left",
        "Space E": "Open explorer here, or focus the Changes tree in a diff", ":explore": "Open project explorer in this window",
        ":tabnew": "Open a new layout tab", ":tabedit" => ":tabnew": "Open a file in a new layout tab", ":tabclose": "Close the current tab",
        ":split" => "Ctrl-w s": "Split below", ":vsplit" => "Ctrl-w v": "Split right",
    ),
    group!([File] "n";
        "Ctrl-n": "Next same-symbol occurrence in this Rust buffer (rust-analyzer)",
        "Ctrl-p": "Previous same-symbol occurrence in this Rust buffer (rust-analyzer)",
        "o": "Open line below in Insert", "O": "Open line above in Insert", "[Space": "Open blank line above", "]Space": "Open blank line below",
        "J": "Join lines", "gJ": "Join lines without adding space", ">>": "Indent line", "<<": "Unindent line",
        "Ctrl-a": "Increase number", "Ctrl-x": "Decrease number",
        ">p": "Indent last change", "<p": "Unindent last change", "gcc": "Toggle line comment", "gco": "Open comment below", "gcO": "Open comment above",
        "gs": "Surround the current word", "ys{motion}{pair}": "Surround the motion or text object target", "yss{pair}": "Surround the current line", "ds": "Delete surround", "cs": "Change surround",
        "gf": "Open file, URL, or rendered link at the caret", "gF": "Open file or link at its referenced line",
        "Ctrl-t": "Return from definition jump", "sd": "Find diagnostics", "[d": "Previous diagnostic", "]d": "Next diagnostic", "d;": "Show diagnostic details",
        "Ctrl-q": "Toggle the tab's quickfix window",
        "[t": "Previous TODO comment", "]t": "Next TODO comment", "[c": "Previous Git hunk", "]c": "Next Git hunk",
        "g/": "Preview or focus Git hunk", "g.": "Stage Git hunk", "g>": "Stage all hunks in saved buffer", "g,": "Revert Git hunk in buffer", "g<": "Revert all unstaged hunks in buffer", "gl": "Blame line in HEAD", "gL": "Show or focus full Git blame",
        ":copy": "Copy to system clipboard", ":paste": "Paste from system clipboard", ":copypath": "Copy file path", ":copylink": "Copy GitHub whole-file link", "y!": "Show process working directory",
        ":w": "Save file", "Ctrl-s" => ":w": "Save file", ":wq": "Save and close window", "ZZ" => ":wq": "Save and close window",
        ":e": "Open or reload file", ":history": "Browse undo history", "yow": "Toggle soft wrap", "[ow": "Disable soft wrap", "]ow": "Enable soft wrap", "yos": "Toggle spell-check", "[os": "Disable spell-check", "]os": "Enable spell-check", "z=": "Show spelling suggestions", "zg": "Add word to dictionary",
    ),
    group!([File] "v";
        ":copylink": "Copy GitHub link to selected lines",
        "gc": "Toggle line comment", "S": "Surround selection",
        "J": "Join selected lines", "gJ": "Join selected lines without adding space",
        ">": "Indent selected lines", "<": "Unindent selected lines",
        "Ctrl-a": "Increment first number on each selected row", "Ctrl-x": "Decrement first number on each selected row",
        "g Ctrl-a": "Progressive increment on selected rows", "g Ctrl-x": "Progressive decrement on selected rows",
    ),
    group!([File] "ov"; "ih": "Added or modified lines of current Git hunk"),
    group!([File] "nov" @ "rust";
        "[m": "Previous function start", "]m": "Next function start", "[M": "Previous function end", "]M": "Next function end",
    ),
    group!([File] "n" @ "rust";
        "Space tsp": "Swap parameter or argument with next", "Space tsP": "Swap parameter or argument with previous",
        "Space tsf": "Swap function with next", "Space tsF": "Swap function with previous",
        "gd": "Go to definition", "grr": "Find references", "gri": "Find implementations", "grs": "Find workspace symbols",
        "K": "Show symbol help", "grn": "Rename symbol", "gra": "Show code actions", "gq": "Format Rust buffer",
    ),
    group!([File] "n" @ "python";
        "gd": "Go to definition", "grr": "Find references", "gri": "Find implementations if supported", "grs": "Find document symbols",
        "K": "Show symbol help", "gq": "Apply safe Ruff fixes, sort imports, and format Python",
    ),
    group!([File] "n" @ "js-ts";
        "gd": "Go to definition", "grr": "Find references", "gri": "Find implementations if supported", "grs": "Find document symbols",
        "K": "Show symbol help", "gq": "Format JavaScript or TypeScript with Prettier",
    ),
    group!([File] "n" @ "rendered-markdown";
        "]i": "Next image in rendered Markdown", "[i": "Previous image in rendered Markdown",
        "]v": "Next video in rendered Markdown", "[v": "Previous video in rendered Markdown",
        "Enter": "Pause or resume the video at the caret",
        "K": "Show link destination (repeat to focus)"),
    group!([File] "n";
        "sh": "Find Markdown headings",
        "]]": "Next Markdown heading", "[[": "Previous Markdown heading",
        "]{1–6}": "Next Markdown heading at exact level", "[{1–6}": "Previous Markdown heading at exact level"),
    group!([File] "n" @ "angular";
        "gd": "Go to Angular template definition", "K": "Show Angular template symbol help",
        "gq": "Format Angular component template with Prettier",
    ),
    group!([File] "ov" @ "rust"; "if": "Inner function", "af": "A function", "ia": "Inner parameter or argument", "aa": "A parameter or argument"),
    group!([File] "ov" @ "python"; "if": "Inner function", "af": "A function", "ic": "Inner class", "ac": "A class", "iy": "Inner docstring", "ay": "A docstring"),
    group!([File, Picker, Search, Prompt] "i";
        "Esc": "Return to Normal mode", "Backspace": "Delete previous character", "Delete": "Delete next character",
        "Ctrl-w": "Delete previous word", "Ctrl-u": "Delete to start of line",
        "Left Arrow": "Move left", "Right Arrow": "Move right", "Home": "Start of line", "Ctrl-a" => "Home": "Start of line", "End": "End of line",
    ),
    group!([File] "i";
        "Ctrl-c" => "Esc": "Return to Normal mode", "Enter": "Insert newline", "Tab": "Accept completion, advance argument, or indent",
        "Up Arrow": "Move up or select previous completion", "Down Arrow": "Move down or select next completion",
        "Ctrl-p" => "Up Arrow": "Select previous completion", "Ctrl-n" => "Down Arrow": "Select next completion",
        "Ctrl-Space": "Show completion or its documentation", "Ctrl-e": "Dismiss completion or move to line end",
        "Ctrl-d": "Scroll completion documentation down", "Ctrl-u": "Scroll completion documentation up when open", "Ctrl-s": "Save file",
    ),
    group!([Explorer] "n"; "gf": "Move to the highlighted file"),
    group!([File, Explorer] "n"; "Space ga": "Stage all saved changes in the project Git worktree"),
    group!([File, GitDiff] "n";
        ":blame": "Show read-only file blame; press ~ for the first parent",
        ":gitblame" => ":blame": "Show read-only file blame",
        ":Git blame" => ":blame": "Show read-only file blame"),
    group!([File, Explorer, GitDiff] "n";
        ":gitdiff": "Show changes left to stage for the current file", ":gitdiffall": "Show the repository's changed files",
        "Space gd" => ":gitdiffall": "Show the repository's changed files"),
    group!([GitDiff] "n";
        "Space e": "Show or focus the changed-file tree", "Space E" => "Space e": "Show or focus the changed-file tree",
        "Ctrl-h": "Focus the changed-file tree", "Ctrl-l": "Focus the comparison",
        "/": "Search tree rows forward", "?": "Search tree rows backward", "n": "Repeat tree search", "N": "Repeat tree search in reverse",
        "j": "Move or scroll down", "k": "Move or scroll up", "Enter": "Expand a directory or compare the selected file",
        "h": "Pan the comparison left", "l": "Pan the comparison right",
        "[c": "Previous Git hunk", "]c": "Next Git hunk",
        "[f": "Previous changed file in the gitdiffall comparison", "]f": "Next changed file in the gitdiffall comparison",
        ":gitdiffrefresh": "Refresh the gitdiffall changed-file list without switching files",
        ":diffbase": "Compare a conflict against Base (read-only)",
        ":diffours": "Compare a conflict against Ours (read-only)",
        ":difftheirs": "Compare a conflict against Theirs (read-only)",
        ":e": "Refresh the Git comparison", "q": "Close the Git diff view"),
    group!([Terminal] "n";
        "i": "Enter Terminal Input", "a" => "i": "Enter Terminal Input", "I" => "i": "Enter Terminal Input", "A" => "i": "Enter Terminal Input",
    ),
    group!([Terminal] "t";
        "Ctrl-/": "Leave Terminal Input", "Ctrl-_" => "Ctrl-/": "Leave Terminal Input", "Ctrl-\\ Ctrl-n" => "Ctrl-/": "Leave Terminal Input",
        "Ctrl-\\ Ctrl-q": "Quit Den (refuse if files have unsaved changes)",
        "Ctrl-h": "Focus left window", "Ctrl-j": "Focus lower window", "Ctrl-k": "Focus upper window", "Ctrl-l": "Focus right window",
    ),
    group!([Picker] "niv";
        "Ctrl-k": "Select previous result", "Up Arrow" => "Ctrl-k": "Select previous result",
        "Ctrl-j": "Select next result", "Down Arrow" => "Ctrl-j": "Select next result",
        "Tab": "Toggle result mark and advance",
        "Enter": "Open marked buffers or accept the current result", "Ctrl-s": "Open in a split below",
        "Ctrl-q": "Pin marked or filtered file locations and open Quickfix",
        "Ctrl-t": "Cycle Exact, Fuzzy, and Regex", "Ctrl-c": "Close picker",
    ),
    group!([Picker] "i"; "Ctrl-v": "Open result in a split right", "Ctrl-r" => "Ctrl-t": "Cycle Exact, Fuzzy, and Regex", "Ctrl-e" => "End": "End of query"),
    group!([Picker] "n"; "Q": "Close picker", "Esc" => "Q": "Close picker"),
    group!([Keymaps] "niv"; "Ctrl-g": "Toggle originating context or all contexts"),
    group!([Bookmarks] "n"; "dd": "Remove bookmark", "J": "Move bookmark down", "K": "Move bookmark up"),
    group!([Quickfix] "n"; "dd": "Remove quickfix entry"),
    group!([QuickfixWindow] "n";
        "j": "Select next entry", "Down Arrow" => "j": "Select next entry",
        "k": "Select previous entry", "Up Arrow" => "k": "Select previous entry",
        "gg": "Go to first entry", "G": "Go to last entry",
        "0": "Go to start of row", "$": "Go to end of row", "w": "Move to next word", "b": "Move to previous word",
        "/": "Search Quickfix text forward", "?": "Search Quickfix text backward", "n": "Repeat search", "N": "Repeat search in reverse",
        "v": "Select text", "V": "Select rows", "Ctrl-v": "Select a block", "yy": "Yank the current row",
        "Enter": "Visit in last editor window", ":": "Open command prompt",
        "dd": "Remove quickfix entry", "Q": "Close quickfix window", "q" => "Q": "Close quickfix window", "Ctrl-q" => "Q": "Close quickfix window",
        "Ctrl-w c" => "q": "Close quickfix window",
        "Ctrl-k": "Return to the editor", "sk": "Show quickfix window keymaps",
    ),
    group!([File, Terminal, QuickfixWindow] "n"; "@:": "Re-run the last submitted colon command"),
    group!([QuickfixWindow] "v"; "y": "Yank the selection"),
    group!([Search, Prompt] "niv"; "Enter": "Accept prompt", "Ctrl-c": "Cancel prompt"),
    group!([Search, Prompt] "n"; "Esc": "Cancel prompt"),
    group!([Search, Prompt] "i"; "Ctrl-e" => "End": "End of query"),
    group!([Search] "niv"; "Ctrl-t": "Cycle Exact, Fuzzy, and Regex"),
    group!([Search, Prompt] "i";
        "Up Arrow": "Select the history row above (wraps)",
        "Down Arrow": "Select the history row below (wraps)",
        "Tab": "Copy the selected history row into the input"),
];

pub(super) fn bindings(scope: Option<Scope>) -> Vec<Keymap> {
    let mut rows: Vec<_> = GROUPS
        .iter()
        .flat_map(|group| {
            group.contexts.iter().flat_map(move |&context| {
                group
                    .rows
                    .iter()
                    .map(move |&(mapping, alias, description)| Keymap {
                        context,
                        mode: group.mode,
                        mapping,
                        alias,
                        description,
                        language: group.language,
                    })
            })
        })
        .filter(|row| scope.is_none_or(|scope| scope.includes(row)))
        .collect();
    rows.sort_by_cached_key(|row| {
        (
            "nvoti".find(row.mode.chars().next().unwrap_or(' ')),
            row.mode,
            row.mapping.to_ascii_lowercase(),
            row.mapping,
            row.context.label(),
        )
    });
    rows.dedup_by(|a, b| {
        a.context == b.context
            && a.mode == b.mode
            && a.mapping == b.mapping
            && a.description == b.description
    });
    rows
}
