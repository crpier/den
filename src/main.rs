mod bookmark_store;
mod clipboard;
mod command_history_store;
mod config;
mod coverage_store;
mod embedded_terminal;
mod file_position_store;
mod image_attachment;
mod jump_store;
mod lsp_runtime;
mod pi_runtime;
mod spell_runtime;
mod tool_health;
mod usage_store;

use den::{
    document::{Document, is_web_url},
    editing::{
        Command, Input,
        panes::{PaneCommand, PiCommand},
    },
    syntax::Syntax,
    terminal_ui::{self, FrontendEvent, TerminalSession},
    theme::Theme,
    workspace::{
        ConfirmationInput, Effect, NestReply, NestRequest, OpenDocument, OpenedDocument, PiRequest,
        SearchWorker, Workspace,
    },
};
use lsp_runtime::LspRuntime;
use std::{
    collections::VecDeque,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

fn spawn_nest(request: NestRequest, tx: mpsc::Sender<NestReply>) {
    tokio::spawn(async move {
        let _ = tx.send(request.run().await).await;
    });
}

fn spawn_open(request: OpenDocument, tx: mpsc::Sender<OpenedDocument>) {
    tokio::spawn(async move {
        let opened = request.load(history_dir()).await;
        let _ = tx.send(opened).await;
    });
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("den: {error}");
        std::process::exit(1);
    }
}

fn absolute_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn config_dir() -> Option<PathBuf> {
    absolute_env_path("XDG_CONFIG_HOME")
        .or_else(|| absolute_env_path("HOME").map(|home| home.join(".config")))
        .map(|base| base.join("den"))
}

fn load_theme(explicit: Option<PathBuf>, directory: Option<&Path>) -> io::Result<Theme> {
    let required = explicit.is_some();
    let path = explicit.or_else(|| directory.map(|dir| dir.join("theme.json")));
    let Some(path) = path else {
        return Ok(Theme::default());
    };
    match Theme::load(&path) {
        Err(error) if !required && error.kind() == io::ErrorKind::NotFound => Ok(Theme::default()),
        result => result.map_err(|error| {
            io::Error::new(error.kind(), format!("theme {}: {error}", path.display()))
        }),
    }
}

fn state_dir() -> Option<PathBuf> {
    let base = absolute_env_path("XDG_STATE_HOME").or_else(|| {
        absolute_env_path("HOME").map(|home| {
            if cfg!(target_os = "macos") {
                home.join("Library/Application Support")
            } else {
                home.join(".local/state")
            }
        })
    })?;
    Some(base.join("den"))
}

fn history_dir() -> Option<PathBuf> {
    Some(state_dir()?.join("undo"))
}

async fn restore_session_state(workspace: &mut Workspace, directory: PathBuf) -> io::Result<()> {
    let (bookmarks, jumps, usage, commands, explorations) =
        tokio::task::spawn_blocking(move || {
            (
                bookmark_store::load(&directory.join("bookmarks")),
                jump_store::load(&directory.join("jumps")),
                usage_store::load(&directory.join("usage")),
                command_history_store::load(&directory.join("prompt")),
                coverage_store::load(&directory.join("exploration")),
            )
        })
        .await
        .map_err(io::Error::other)?;
    let mut warnings = Vec::new();
    match bookmarks {
        Ok(entries) => workspace.restore_bookmarks(entries),
        Err(error) => warnings.push(format!("Cannot read project bookmarks: {error}")),
    }
    match jumps {
        Ok(entries) => workspace.restore_jumps(entries),
        Err(error) => warnings.push(format!("Cannot load jump history: {error}")),
    }
    match usage {
        Ok(counts) => workspace.set_usage_baseline(counts),
        Err(error) => warnings.push(format!("Cannot load command usage: {error}")),
    }
    match commands {
        Ok(entries) => workspace.restore_command_history(entries),
        Err(error) => warnings.push(format!("Cannot load command history: {error}")),
    }
    match explorations {
        Ok(state) => workspace.restore_coverage_state(state),
        Err(error) => warnings.push(format!("Cannot load explorations: {error}")),
    }
    if !warnings.is_empty() {
        workspace.message = warnings.join("; ");
    }
    Ok(())
}

async fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--help"))
        || first.as_deref() == Some(std::ffi::OsStr::new("-h"))
    {
        println!(
            "Den — modal text editor\n\nUsage: den [--theme PATH] [FILE | URL | --last-file | --restore | --agent]\n\n\
             URL: open an HTTP(S) document read-only, without writing a local copy\n\
             --last-file: reopen the most recent available file from Den's history\n\
             --restore: reopen this project's file layout and remember it on quit\n\
             --agent: open a native Pi conversation in the current directory (requires pi on PATH)\n\n\
             Config: ~/.config/den/config.toml (or under $XDG_CONFIG_HOME); terminal shells default to fish, then bash\n\
             Theme: Catppuccin Macchiato by default; override with ~/.config/den/theme.json or --theme PATH\n\n\
             Normal: h/j/k/l, 0/^/$, gg/G, w/b/e, W/B/E, f/F/t/T, d/c/y, p/P, r, J, .\n\
             Text objects: i/a + word, delimiter, quote, or paragraph (w/W, (), [], {{}}, <>, p)\n\
             Structure: Rust/Python if/af, Python ic/ac and iy/ay, Rust ia/aa; [m/]m and [M/]M jump in Rust\n\
             More objects: is/as identifier part, i_/a_ line body, operator n near end-of-line, operator r rest of paragraph\n\
             Rust swaps: Sp/SP parameter or argument; Sf/SF function\n\
             Visual: v/V/Ctrl-v, o swaps ends, gv reselects, d/c/y, p/P replace, Esc cancels\n\
             Insert: i/a/I/A/o/O; Ctrl-w deletes a word; Ctrl-a/e move to line start/end; Escape returns\n\
             Macros: qa records, q stops, @a plays, @@ repeats; prefix a count to repeat\n\
             Scroll: Ctrl-d/u move half a pane, Ctrl-f/b a full page; zt/zz/zb position the cursor line\n\
             Jumps: Ctrl-o/i go back/forward; :nearback retraces routine movement\n\
             Reports: :usage for binding counts, :messages for feedback, :health [TOOL] for external tools\n\
             Project root: :project PATH sets an override; :project! returns to automatic scope\n\
             Search: / and ? preview matches; Ctrl-t cycles Exact, Fuzzy, Regex; Visual // finds the selection; n/N navigate\n\
             Substitute: :s/old/new/ line, :%s/old/new/g buffer, Visual :s selected lines\n\
               g all per line, c confirm (y/n/a; Esc cancels batch), // reuse local search\n\
             Project search: s/ literal, s? whole-word literal, sw word at caret; sl live regex, sW live whole-word regex\n\
             Search options: Ctrl-y changes case matching; Ctrl-d toggles disk only in project search\n\
             Quickfix: Ctrl-q pins results; sq lists; [q/]q previous/next, [Q/]Q first/last; :qolder/:qnewer list history\n\
             Resume work: sr last picker; so recent files; sp visits projects; mm bookmark, ma/ms/md/mf jump, mq manage\n\
             Shells: :term and mg open shells in this window; Ctrl-/ toggles the bottom shell; Ctrl-\\ Ctrl-n inspects output\n\
             Quit from Terminal Input: Ctrl-\\ then Ctrl-q (same unsaved-file guard as :qa)\n\
             Git: ]c/[c hunk jumps, g/ preview, g. stage saved hunk, g, reset buffer hunk, gl blame, sgc changed files, gD repository changes\n\
             More pickers: sF filesystem, sd diagnostics, sto TODOs, sk keybindings\n\
             Review: g; diagnostic details; gA stages the project; :gitdiffall --staged reviews the index\n\
             Agent drafts: Ctrl-s keeps text in memory, Ctrl-y submits, Ctrl-g steers Nest\n\
             Pi: Space Space p opens Pi, Space Space i edits its draft, Visual Space Space a adds a selection\n\
             Exploration: su chooses an exploration; sU browses its files\n\
             Markdown: gm or :render toggles between source and rendered view\n\
             Window options: yow toggles wrap, [ow/]ow disable/enable; yos toggles spell-check, [os/]os disable/enable\n\
             Spelling: z= suggests, zg adds a word; y! displays the working directory\n\
             Other tools: :copypath, :copylink (GitHub), [Space/]Space blank line, grn Rust rename, :renamereview save/undo, gra quick fixes\n\
             Panes: :split [FILE], :vsplit [FILE]; Ctrl-w h/j/k/l moves, w cycles, c closes\n\
             Pickers: sf or :files for Git files, s then Space or :buffers for open documents; Ctrl-t cycles Exact, Fuzzy, Regex\n\
             Language navigation: gd definition, grr references, gri implementations, grs document symbols\n\
             Formatting: gq runs rustfmt for Rust or Ruff fixes, import sorting and formatting for Python without saving\n\
             History: u, Ctrl-r, :history (j/k then Enter to visit a revision)\n\
             Git: g> stages all hunks in the saved buffer; g< resets all unstaged hunks in the buffer only\n\
             Other edits: gs/ds/cs surrounds, visual S, gcc/visual gc, gco/gcO start comments, >>/<<, >p/<p last change\n\
             Clipboard: Space y plus a motion (or Visual selection); :copy copies the unnamed register; :paste inserts clipboard text\n\
             Clipboard recovery: :putcut, :retrycut; :copyfile PATH exports oversized copies\n\
             File: :e FILE, :w [PATH], :wq; Ctrl-s saves; :compare reviews disk changes; :recreate restores a deleted file\n\
             Quit: Q or :q closes, :qa exits; review unsaved work first. ZQ or :q! forces a close; :qa! forces exit\n\
             Buffers: [b/]b cycle, Ctrl-6 switches to this window’s alternate; Space d or :bd closes the buffer\n\
             Tabs: :tabnew [FILE], gt/gT switch layouts, :tabclose closes the tab\n\
             Explorer: Space e opens or focuses the left split; Space E opens in this window\n\n\
             Registers: prefix an operation with a double quote and a-z, 0-9, -, or _.\n\
             Uppercase appends to a named register. See README.md for scope and details."
        );
        return Ok(());
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("den {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let mut args = first.into_iter().chain(args);
    let mut theme_path = None;
    let mut path = None;
    let mut last_file = false;
    let mut restore_project = false;
    let mut agent = false;
    let mut options = true;
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
        } else if options && arg == "--theme" {
            if theme_path.is_some() {
                return Err(io::Error::other("expected at most one --theme PATH"));
            }
            theme_path =
                Some(PathBuf::from(args.next().ok_or_else(|| {
                    io::Error::other("expected a path after --theme")
                })?));
        } else if options && arg == "--last-file" {
            if std::mem::replace(&mut last_file, true) {
                return Err(io::Error::other("expected at most one --last-file"));
            }
        } else if options && arg == "--restore" {
            if std::mem::replace(&mut restore_project, true) {
                return Err(io::Error::other("expected at most one --restore"));
            }
        } else if options && arg == "--agent" {
            if std::mem::replace(&mut agent, true) {
                return Err(io::Error::other("expected at most one --agent"));
            }
        } else if path.replace(PathBuf::from(arg)).is_some() {
            return Err(io::Error::other(
                "expected at most one file or URL; see --help",
            ));
        }
    }
    if restore_project && (agent || last_file || path.is_some()) {
        return Err(io::Error::other(
            "--restore cannot be combined with a file, URL, --agent, or --last-file",
        ));
    }
    if agent && (last_file || path.is_some()) {
        return Err(io::Error::other(
            "--agent cannot be combined with a file, URL, or --last-file",
        ));
    }
    if last_file && path.is_some() {
        return Err(io::Error::other(
            "--last-file cannot be combined with an explicit file or URL",
        ));
    }
    let config_dir = config_dir();
    let config = config::Config::load(config_dir.as_deref())?;
    let theme = load_theme(theme_path, config_dir.as_deref())?;
    let web_url = path
        .as_deref()
        .and_then(Path::to_str)
        .filter(|arg| is_web_url(arg))
        .map(str::to_owned);
    let path = path.filter(|_| web_url.is_none());
    let mut startup_state = state_dir();
    let position_dir = startup_state.as_ref().map(|dir| dir.join("cursor"));
    let load_positions_from = position_dir.clone();
    let (document, positions) = tokio::task::spawn_blocking(move || {
        let mut positions = load_positions_from.as_deref().map_or_else(Vec::new, |dir| {
            file_position_store::load(dir).unwrap_or_else(|error| {
                eprintln!("den: cannot load file positions: {error}");
                Vec::new()
            })
        });
        let history = history_dir();
        let open = |path: &Path| match &history {
            Some(dir) => Document::open_with_history(path, dir),
            None => Document::open(path),
        };
        let document = if let Some(path) = path {
            open(&path)?
        } else if last_file {
            positions
                .sort_unstable_by(|a, b| b.timestamp.cmp(&a.timestamp).then(a.path.cmp(&b.path)));
            positions
                .iter()
                .find_map(|entry| {
                    open(entry.path.as_ref())
                        .ok()
                        .filter(Document::has_saved_content)
                })
                .unwrap_or_else(|| Document::from_text(""))
        } else {
            Document::from_text("")
        };
        Ok::<_, io::Error>((document, positions))
    })
    .await
    .map_err(io::Error::other)??;
    let (mut workspace, project_store) = if restore_project {
        let launch = std::env::current_dir()?;
        let state = startup_state
            .clone()
            .ok_or_else(|| io::Error::other("--restore requires a state directory"))?;
        tokio::task::spawn_blocking(move || {
            den::workspace::ProjectWorkspace::open(&launch, &state, positions)
        })
        .await
        .map_err(io::Error::other)?
    } else {
        let mut workspace = if let Some(url) = web_url {
            Workspace::open_web(&url).await.map_err(|error| {
                io::Error::new(error.kind(), format!("Cannot open document: {error}"))
            })?
        } else {
            Workspace::new(document)
        };
        workspace.restore_file_positions(positions);
        (workspace, None)
    };
    workspace.use_confirmation_fences();
    workspace.set_scratch_history_dir(history_dir());
    let bookmark_dir = startup_state.as_ref().map(|dir| dir.join("bookmarks"));
    let jump_dir = startup_state.as_ref().map(|dir| dir.join("jumps"));
    let usage_dir = startup_state.as_ref().map(|dir| dir.join("usage"));
    let command_history_dir = startup_state.as_ref().map(|dir| dir.join("prompt"));
    let coverage_dir = startup_state.as_ref().map(|dir| dir.join("exploration"));

    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (mut session, reader) = TerminalSession::new()?;
    let (input_tx, mut input_rx) = mpsc::channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    // The reader orders the handoff marker after the input it has drained.
    let picker_fence = Arc::new(AtomicUsize::new(0));
    let reader_fence = picker_fence.clone();
    let input_worker = thread::spawn(move || {
        // A key can request a fence, and consuming that fence can start a
        // handoff whose reply needs another. Don't sleep through either, but
        // return to the idle interval quickly when nothing follows the key.
        const HANDOFF_WINDOW: Duration = Duration::from_millis(32);
        let mut responsive_until = Instant::now();
        while !worker_stop.load(Ordering::Relaxed) {
            let fence = reader_fence.load(Ordering::Relaxed);
            let timeout = if fence != 0 {
                12 // Preserve the quiet interval that drains the accepting burst.
            } else if Instant::now() < responsive_until {
                4
            } else {
                50
            };
            let event = match terminal_ui::poll_event(&reader, Duration::from_millis(timeout)) {
                Ok(false) => {
                    if fence != 0
                        && reader_fence
                            .compare_exchange(fence, 0, Ordering::Relaxed, Ordering::Relaxed)
                            .is_ok()
                    {
                        if input_tx.blocking_send((fence, None)).is_err() {
                            break;
                        }
                        responsive_until = Instant::now() + HANDOFF_WINDOW;
                    }
                    continue;
                }
                Ok(true) => terminal_ui::read_event(&reader),
                Err(error) => Err(error),
            };
            let failed = event.is_err();
            let user_input = matches!(
                event,
                Ok(terminal_ui::TerminalEvent::Key(_) | terminal_ui::TerminalEvent::Paste(_))
            );
            if input_tx.blocking_send((0, Some(event))).is_err() || failed {
                break;
            }
            if user_input {
                responsive_until = Instant::now() + HANDOFF_WINDOW;
            }
        }
    });
    let (save_tx, mut save_rx) = mpsc::channel(1);
    let (explorer_tx, mut explorer_rx) = mpsc::channel(1);
    let (diff_tx, mut diff_rx) = mpsc::channel(1);
    let (nest_tx, mut nest_rx) = mpsc::channel(2);
    let (pi_tx, mut pi_rx) = mpsc::channel(4);
    let mut pi = pi_runtime::PiRuntime::default();
    let mut diff_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut coverage_task: Option<tokio::task::JoinHandle<den::workspace::CoverageScanReply>> =
        None;
    let (format_tx, mut format_rx) = mpsc::channel(1);
    let mut ruff_target = None;
    let mut ruff_task: Option<tokio::task::JoinHandle<den::workspace::RuffResult>> = None;
    let mut spell = spell_runtime::SpellRuntime::new(state_dir().map(|dir| dir.join("spell")));
    let (refactor_check_tx, mut refactor_check_rx) = mpsc::channel(1);
    let (rename_tx, mut rename_rx) = mpsc::channel(1);
    let (git_refresh_tx, mut git_refresh_rx) = mpsc::channel(1);
    let (git_stage_tx, mut git_stage_rx) = mpsc::channel(1);
    let (branch_tx, mut branch_rx) = mpsc::channel(1);
    let (git_read_tx, mut git_read_rx) = mpsc::channel(1);
    let mut git_read_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut last_git_snapshot = None;
    let mut git_due = Instant::now();
    let mut git_running = false;
    let (open_tx, mut open_rx) = mpsc::channel(1);
    let mut picker_reply = None;
    let mut guarded_diff_reply = None;
    let mut deferred_choice = None;
    let mut draining_input = false;
    let mut rejection_message = None;
    // One completion per saving document; apply close intents only after
    // previously queued keys have reached the window that received them.
    let mut queued_close_saves = Vec::new();
    let mut handoff = 0usize;
    let mut fence_picker_handoff = || {
        handoff = handoff.wrapping_add(1).max(1);
        picker_fence.store(handoff, Ordering::Relaxed);
        handoff
    };
    let mut expected_fence = 0;
    let (check_tx, mut check_rx) = mpsc::channel(1);
    let (reload_tx, mut reload_rx) = mpsc::channel(1);
    let (clipboard_tx, mut clipboard_rx) = mpsc::channel(1);
    let (image_tx, mut image_rx) =
        mpsc::channel::<(u64, io::Result<image_attachment::LoadedImage>)>(1);
    let (health_tx, mut health_rx) = mpsc::channel(1);
    let mut health_running = false;
    let mut queued_health: Option<(u64, Option<String>)> = None;
    let (search_tx, mut search_rx) = mpsc::channel(1);
    let mut search_worker = Some(SearchWorker::default());
    let mut queued_search = VecDeque::<den::workspace::SearchRequest>::new();
    let mut substitution_typeahead = VecDeque::new();
    let (picker_tx, mut picker_rx) = mpsc::channel(1);
    let (picker_preview_tx, mut picker_preview_rx) = mpsc::channel(1);
    let mut picker_preview_running = false;
    let mut queued_picker_preview = None::<den::workspace::PickerPreviewRequest>;
    let (path_tx, mut path_rx) = mpsc::channel(1);
    let mut path_running = false;
    let mut queued_path: Option<den::workspace::PathCompletionRequest> = None;
    let mut picker_running = false;
    // An active Keymaps filter and its parked picker can each own work.
    let mut queued_pickers = Vec::<den::workspace::PickerRequest>::new();
    let mut lsp = LspRuntime::new();
    let (markdown_tx, mut markdown_rx) = mpsc::channel(1);
    let mut markdown_running = false;
    let (pi_history_tx, mut pi_history_rx) = mpsc::channel(1);
    let mut pi_history_running = false;
    let mut queued_pi_history = None;
    let (syntax_tx, mut syntax_rx) = mpsc::channel(1);
    let mut syntax = Syntax::default();
    let mut syntax_cancel = None;
    let mut terminals = embedded_terminal::Terminals::new(config.shell);
    let (shell_wake, mut shell_updates) = mpsc::channel(1);
    let mut check_pending = false;
    let mut last_checked = None;
    let mut file_tick = tokio::time::interval(Duration::from_secs(1));
    file_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    if agent
        && let Some(Effect::Pi(request)) =
            workspace.execute(Command::Pane(PaneCommand::Pi(PiCommand::Open(None))))
    {
        pi.request(request, &pi_tx, &mut workspace);
    }
    let result: io::Result<()> = async {
        loop {
            if picker_reply.as_ref().is_some_and(|reply| !workspace.guarded_open_reply(reply)) {
                workspace.track_coverage_jump(|workspace| workspace.finish_open(picker_reply.take().unwrap()));
            }
            if let Some((document, request)) = workspace.next_close_save() {
                let pane = workspace.active_pane();
                let tx = save_tx.clone();
                tokio::spawn(async move {
                    let saved = tokio::task::spawn_blocking(move || request.write()).await
                        .map_err(io::Error::other).and_then(|r| r);
                    let _ = tx.send((document, pane, saved, false)).await;
                });
            }
            if let Some(Effect::GitDiff(request)) = workspace.next_coverage_open() {
                if let Some(previous) = diff_task.take() { previous.abort(); }
                let tx = diff_tx.clone();
                diff_task = Some(tokio::spawn(async move { let _ = tx.send(request.load(history_dir()).await).await; }));
            }
            let coverage_scan_deadline = if coverage_task.is_none() {
                let (request, deadline) = workspace.next_coverage_scan(Instant::now());
                if let Some(request) = request {
                    coverage_task = Some(tokio::spawn(request.run()));
                }
                deadline
            } else {
                None
            };
            if let Some(request) = workspace.next_git_diff_update() {
                if let Some(previous) = diff_task.take() { previous.abort(); }
                let tx = diff_tx.clone();
                diff_task = Some(tokio::spawn(async move { let _ = tx.send(request.load(history_dir()).await).await; }));
            }
            if let Some(request) = workspace.next_explorer_follow() {
                let tx = explorer_tx.clone();
                tokio::spawn(async move { let _ = tx.send(request.run().await).await; });
            }
            let progress = lsp.before_draw(&mut workspace);
            workspace.resume_diagnostic_display();
            let before_sizes = workspace.terminal_sizes().clone();
            terminals.sync(&mut workspace, &shell_wake);
            if let Some(request) = workspace.take_pi_quit_request() {
                pi.request(request, &pi_tx, &mut workspace);
            }
            workspace.flush_pi_view();
            if !pi_history_running
                && let Some(request) = workspace.next_pi_history_page().or_else(|| queued_pi_history.take())
            {
                let tx = pi_history_tx.clone();
                pi_history_running = true;
                tokio::task::spawn_blocking(move || { let _ = tx.blocking_send(request.run()); });
            }
            let mut markdown_deadline = None;
            if !markdown_running {
                let (update, deadline) = workspace.next_markdown_update(Instant::now());
                markdown_deadline = deadline;
                if let Some(update) = update {
                    let tx = markdown_tx.clone();
                    markdown_running = true;
                    tokio::task::spawn_blocking(move || { let _ = tx.blocking_send(update.run()); });
                }
            }
            let draw_deadline = session.draw(&mut workspace, &theme, &mut syntax, Some(progress))?;
            let coverage_deadline = match workspace.tick_coverage(Instant::now()) {
                den::workspace::CoverageTick::Idle => None,
                den::workspace::CoverageTick::Wait(at) => Some(at),
                den::workspace::CoverageTick::Changed => continue,
            };
            terminals.request_viewports(&workspace);
            if workspace.should_quit { break; }
            if &before_sizes != workspace.terminal_sizes() { continue; }
            spell.schedule(&mut workspace);
            let target = workspace.ruff_target();
            if target != ruff_target {
                ruff_target = target;
                if let Some(task) = ruff_task.take() { task.abort(); }
                ruff_task = target.and_then(|id| workspace.ruff_check(id)).map(|request| {
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(180)).await;
                        request.run().await
                    })
                });
            }
            if let Some(request) = workspace.next_picker_preview() {
                queued_picker_preview = Some(request);
            }
            if !picker_preview_running
                && let Some(request) = queued_picker_preview.take().filter(|request| !request.canceled())
                    .or_else(|| workspace.next_picker_rows())
            {
                // A preview may be held on the same file as a canceled open.
                // The single read-only thread should not delay runtime shutdown.
                let tx = picker_preview_tx.clone();
                picker_preview_running = thread::Builder::new().name("den-picker-preview".into()).spawn(move || {
                    let _ = tx.blocking_send(request.run());
                }).is_ok();
            }
            let git_snapshot = workspace.git_snapshot();
            if git_snapshot != last_git_snapshot {
                last_git_snapshot = git_snapshot.clone();
                git_due = Instant::now() + Duration::from_millis(120);
            }
            if !git_running && Instant::now() >= git_due
                && let Some(request) = git_snapshot.clone().and_then(|snapshot| workspace.git_refresh(snapshot))
            {
                git_running = true;
                git_due = Instant::now() + Duration::from_secs(1);
                let tx = git_refresh_tx.clone();
                tokio::spawn(async move { let _ = tx.send(request.run().await).await; });
            }
            if syntax_cancel.is_none() && let Some(request) = syntax.next_request() {
                let cancel = Arc::new(AtomicUsize::new(0));
                syntax_cancel = Some(cancel.clone());
                let tx = syntax_tx.clone();
                tokio::spawn(async move {
                    let worker_cancel = cancel.clone();
                    let worker = tokio::task::spawn_blocking(move || request.run(&worker_cancel));
                    tokio::pin!(worker);
                    let response = tokio::select! {
                        result = &mut worker => result,
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {
                            cancel.store(1, Ordering::Relaxed);
                            worker.await
                        }
                    };
                    let _ = tx.send(response).await;
                });
            }
            // One worker, with foreground requests taking priority over highlight refresh.
            queued_search.retain(|request| !request.canceled());
            let (search_request, search_deadline) = if search_worker.is_some() {
                if let Some(request) = queued_search.pop_front() { (Some(request), None) }
                else { workspace.next_search_refresh(Instant::now()) }
            } else { (None, None) };
            if let Some(request) = search_request {
                let mut worker = search_worker.take().unwrap();
                let tx = search_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let response = worker.run(request);
                    let _ = tx.blocking_send((worker, response));
                });
            }
            queued_pickers.retain(|request| !request.canceled());
            let mut picker_deadline = None;
            if !picker_running {
                let now = Instant::now();
                if let Some(index) = queued_pickers.iter().position(|request| request.not_before().is_none_or(|deadline| deadline <= now)) {
                    let request = queued_pickers.remove(index);
                    picker_running = true;
                    let tx = picker_tx.clone();
                    tokio::task::spawn_blocking(move || { let _ = tx.blocking_send(request.run()); });
                } else {
                    picker_deadline = queued_pickers.iter().filter_map(den::workspace::PickerRequest::not_before).min();
                }
            }
            if !path_running && let Some(request) = queued_path.take()
                .filter(|request| workspace.completion_pending(request.id()))
                .or_else(|| workspace.next_prompt_path_completion())
            {
                path_running = true;
                let tx = path_tx.clone();
                tokio::task::spawn_blocking(move || { let _ = tx.blocking_send(request.run()); });
            }
            lsp.schedule(&mut workspace, &mut syntax, Instant::now());
            let redraw_deadline = session.toast_deadline().into_iter().chain(draw_deadline).chain(coverage_deadline).chain(markdown_deadline).min();
            let spell_deadline = spell.deadline();
            let yank_deadline = workspace.yank_deadline();
            if !health_running && let Some((id, tool)) = queued_health.take() {
                health_running = true;
                let tx = health_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let _ = tx.blocking_send((id, tool_health::report(tool.as_deref())));
                });
            }
            if let Some(directory) = startup_state.take() {
                // Paint the file at its restored caret before unrelated state I/O.
                // Restore the command state before dispatching any buffered input.
                restore_session_state(&mut workspace, directory).await?;
                if !workspace.message.is_empty() { continue; }
            }
            let waiting_for_substitution = workspace.substitution_submission_pending();
            if workspace.request_confirmation_fence() {
                expected_fence = fence_picker_handoff();
            }
            tokio::select! {
                _ = async { tokio::time::sleep_until(spell_deadline.unwrap().into()).await }, if spell_deadline.is_some() => {},
                _ = async { tokio::time::sleep_until(yank_deadline.unwrap().into()).await }, if yank_deadline.is_some() => workspace.expire_yank(Instant::now()),
                _ = async { tokio::time::sleep_until(redraw_deadline.unwrap().into()).await }, if redraw_deadline.is_some() => {},
                _ = async { tokio::time::sleep_until(coverage_scan_deadline.unwrap().into()).await }, if coverage_scan_deadline.is_some() => {},
                reply = async { coverage_task.as_mut().unwrap().await }, if coverage_task.is_some() => {
                    coverage_task = None;
                    if let Ok(reply) = reply {
                        workspace.finish_coverage_scan(reply, Instant::now());
                    }
                },

                _ = async { tokio::time::sleep_until(picker_deadline.unwrap().into()).await }, if picker_deadline.is_some() => {},
                _ = async { tokio::time::sleep_until(search_deadline.unwrap().into()).await }, if search_deadline.is_some() => {},
                _ = terminate.recv() => break,
                _ = hangup.recv() => break,
                _ = interrupt.recv() => break,
                Some((document, pane, saved, quit_after)) = save_rx.recv() => {
                    if quit_after || workspace.save_may_close_buffer(document) {
                        queued_close_saves.push((document, pane, saved, quit_after));
                        expected_fence = fence_picker_handoff();
                    } else {
                        workspace.finish_pane_save(document, pane, saved, quit_after);
                    }
                },
                Some(document) = open_rx.recv() => {
                    if workspace.guarded_open_reply(&document) {
                        picker_reply = Some(document);
                        expected_fence = fence_picker_handoff();
                    } else {
                        workspace.track_coverage_jump(|workspace| workspace.finish_open(document));
                    }
                },
                Some(reply) = explorer_rx.recv() => workspace.finish_explorer(reply),
                Some(reply) = nest_rx.recv() => workspace.finish_nest(reply),
                Some(update) = pi_rx.recv() => {
                    let question = workspace.pi_question_input_sequence();
                    if let Some(request) = workspace.finish_pi(update) {
                        pi.request(request, &pi_tx, &mut workspace);
                    }
                    if question != workspace.pi_question_input_sequence() {
                        draining_input = true;
                        expected_fence = fence_picker_handoff();
                    }
                },
                Some(reply) = diff_rx.recv() => {
                    if workspace.guarded_diff_reply(&reply) {
                        guarded_diff_reply = Some(reply);
                        expected_fence = fence_picker_handoff();
                    } else {
                        workspace.finish_git_diff(reply);
                    }
                },
                event = lsp.receive() => {
                    if let Some(request) = workspace.track_coverage_jump(|workspace| lsp.finish(event, workspace, &mut syntax, Instant::now())) {
                        spawn_open(request, open_tx.clone());
                    }
                }
                Some(observation) = reload_rx.recv() => workspace.finish_reload(observation),
                Some(result) = clipboard_rx.recv() => workspace.finish_clipboard(result),
                Some((id, result)) = image_rx.recv() => {
                    match result {
                        Ok(image) => {
                            if workspace.finish_pi_image(id, Ok(image.image.clone())) {
                                session.remember_image(&image.image, image.thumbnail, image.preview);
                            }
                        }
                        Err(error) => { workspace.finish_pi_image(id, Err(error)); }
                    }
                }
                Some((id, rows)) = health_rx.recv() => {
                    health_running = false;
                    workspace.finish_health(id, rows);
                }
                Some((worker, response)) = search_rx.recv() => {
                    search_worker = Some(worker);
                    if let Some(request) = workspace.track_coverage_jump(|workspace| workspace.finish_search(response)) {
                        workspace.cancel_search_refreshes();
                        queued_search.push_back(request);
                    }
                }
                Some(reply) = pi_history_rx.recv() => {
                    pi_history_running = false;
                    if let Some(request) = workspace.finish_pi_history(reply) {
                        pi.request(request, &pi_tx, &mut workspace);
                    }
                },
                Some(result) = markdown_rx.recv() => {
                    markdown_running = false;
                    workspace.finish_markdown_update(result);
                }
                Some(response) = syntax_rx.recv() => {
                    syntax_cancel = None;
                    if let Ok(response) = response {
                        syntax.finish(response);
                    }
                }
                _ = tokio::time::sleep_until(git_due.into()), if !git_running && git_snapshot.is_some() => {},
                Some(response) = git_refresh_rx.recv() => {
                    git_running = false;
                    workspace.finish_git_refresh(response);
                }
                Some(result) = git_stage_rx.recv() => workspace.finish_git_stage(result),
                Some(result) = branch_rx.recv() => workspace.finish_branch_switch(result),
                Some(response) = git_read_rx.recv() => {
                    if let Some(Effect::Clipboard { copy: Some(text) }) = workspace.finish_git_read(response) {
                        workspace.finish_clipboard(session.copy_to_clipboard(&text).map(|()| None));
                    }
                },
                Some(response) = format_rx.recv() => workspace.finish_format(response),
                result = async { ruff_task.as_mut().unwrap().await }, if ruff_task.is_some() => {
                    ruff_task = None;
                    if let Ok(response) = result { workspace.finish_ruff(response); }
                }
                response = spell.receive() => workspace.finish_spell(response),
                Some(response) = refactor_check_rx.recv() => workspace.finish_refactor_check(response),
                Some(result) = rename_rx.recv() => workspace.finish_rename_save(result),
                Some(response) = path_rx.recv() => {
                    path_running = false;
                    let _ = workspace.finish_completion(response);
                }
                Some(()) = shell_updates.recv() => {},
                Some(response) = picker_preview_rx.recv() => {
                    picker_preview_running = false;
                    workspace.finish_picker_preview(response);
                }
                Some(response) = picker_rx.recv() => {
                    picker_running = false;
                    if let Some(Effect::Picker(request)) = workspace.apply_picker_response(response) {
                        queued_pickers.push(request);
                    } else if workspace.picker_acceptance_ready() {
                        // Keep the picker in charge until already-buffered query
                        // edits and cancellations have had a chance to arrive.
                        expected_fence = fence_picker_handoff();
                    }
                }
                Some((id, observation)) = check_rx.recv() => {
                    check_pending = false;
                    workspace.finish_pane_file_check(id, observation);
                }
                _ = file_tick.tick() => {
                    if let Some(request) = workspace.next_nest_update(Instant::now()) {
                        spawn_nest(request, nest_tx.clone());
                    }
                    if !check_pending && let Some((id, request)) = workspace.next_file_check(last_checked) {
                        last_checked = Some(id);
                        check_pending = true;
                        let tx = check_tx.clone();
                        tokio::spawn(async move {
                            let observation = tokio::task::spawn_blocking(move || request.read()).await
                                .map_err(io::Error::other).and_then(|r| r);
                            let _ = tx.send((id, observation)).await;
                        });
                    }
                }
                (deferred, event) = async {
                    if !waiting_for_substitution && let Some(input) = substitution_typeahead.pop_front() {
                        (Some(input), None)
                    } else {
                        (None, input_rx.recv().await)
                    }
                }, if !waiting_for_substitution || substitution_typeahead.len() < 64 => {
                    // A worker reply may arrive between any two keys. Replay
                    // held keys first, in order, through the ordinary router.
                    let (event, fence, repeat) = if let Some((input, repeat)) = deferred {
                        (Some(FrontendEvent::Input(input)), None, repeat)
                    } else {
                        let (fence, event) = event.ok_or_else(|| io::Error::other("terminal input stopped"))?;
                        if let Some(event) = event {
                            let event = event?;
                            let repeat = terminal_ui::is_key_repeat(&event);
                            (terminal_ui::translate(event), None, repeat)
                        } else {
                            (None, Some(fence), false)
                        }
                    };
                    let event = if fence.is_none() {
                        match event {
                            Some(FrontendEvent::FocusIn) => workspace.refresh_git_diffs(),
                            Some(FrontendEvent::Resize) => workspace.invalidate_confirmation_layout(),
                            _ => {}
                        }
                        if let Some(FrontendEvent::Input(input)) = &event {
                            let cancel = matches!(input, Input::Escape | Input::Control('c'));
                            if waiting_for_substitution {
                                if cancel {
                                    substitution_typeahead.clear();
                                } else {
                                    substitution_typeahead.push_back((input.clone(), repeat));
                                    continue;
                                }
                            }
                            match workspace.route_confirmation_input(
                                input, repeat, draining_input || deferred_choice.is_some(),
                            ) {
                                ConfirmationInput::Ignore => continue,
                                ConfirmationInput::Queued => {
                                    session.dismiss_toast();
                                    continue;
                                }
                                ConfirmationInput::Pass => {}
                            }
                            let cancel_keeps_owner_until_fence = workspace.picker_opening()
                                || workspace.command_opening() || workspace.diff_tree_loading();
                            let generated_cancel = cancel && (workspace.quickfix_cancel_needs_fence()
                                || workspace.pi_queue_cancel_needs_fence());
                            if draining_input || deferred_choice.is_some() {
                                if cancel {
                                    // Leave the opening owner in place until the burst drains.
                                    deferred_choice = cancel_keeps_owner_until_fence.then(|| input.clone());
                                    draining_input = true;
                                }
                                continue;
                            }
                            session.dismiss_toast();
                            if (generated_cancel && !cancel_keeps_owner_until_fence)
                                || workspace.pi_action_needs_fence(input)
                            {
                                // Apply the key to its current owner/selection, before
                                // a ready reply can change it. Drop the rest of the burst.
                                draining_input = true;
                                expected_fence = fence_picker_handoff();
                            } else if workspace.picker_accepts_synchronously(input)
                                || cancel && cancel_keeps_owner_until_fence
                            {
                                deferred_choice = Some(input.clone());
                                expected_fence = fence_picker_handoff();
                                continue;
                            }
                        }
                        event
                    } else if fence == Some(expected_fence) {
                        draining_input = false;
                        if let Some(message) = rejection_message.take() { workspace.message = message; }
                        let mut choice = deferred_choice.take().filter(|_| !workspace.confirmation_owns_input());
                        // A Cancel preceding this marker wins over I/O replies
                        // still held at the fence, even if they arrived first.
                        let cancel = workspace.confirmation_input_drained().or_else(|| {
                            if matches!(choice, Some(Input::Escape | Input::Control('c'))) {
                                choice.take()
                            } else {
                                None
                            }
                        });
                        if let Some(cancel) = cancel {
                            lsp.input(Instant::now());
                            spell.input();
                            let question = workspace.pi_question_input_sequence();
                            let effect = workspace.handle(cancel);
                            if question != workspace.pi_question_input_sequence() {
                                draining_input = true;
                                expected_fence = fence_picker_handoff();
                            }
                            if let Some(Effect::Pi(request @ PiRequest::Reply(_))) = effect {
                                pi.request(request, &pi_tx, &mut workspace);
                            }
                        }
                        for (document, pane, saved, quit_after) in queued_close_saves.drain(..) {
                            workspace.finish_pane_save(document, pane, saved, quit_after);
                        }
                        if let Some(reply) = picker_reply.take() {
                            workspace.track_coverage_jump(|workspace| workspace.finish_open(reply));
                        }
                        if let Some(reply) = guarded_diff_reply.take() {
                            workspace.finish_coverage_diff_jump(reply);
                        }
                        workspace.take_confirmed_input()
                            .or_else(|| choice.filter(|_| !workspace.confirmation_owns_input()))
                            .or_else(|| workspace.take_picker_acceptance())
                            .map(FrontendEvent::Input)
                    } else {
                        None
                    };
                    if let Some(FrontendEvent::Input(input)) = event {
                        lsp.input(Instant::now());
                        spell.input();
                        let question = workspace.pi_question_input_sequence();
                        let effect = workspace.handle(input);
                        if question != workspace.pi_question_input_sequence() {
                            draining_input = true;
                            expected_fence = fence_picker_handoff();
                        }
                        if workspace.take_rejected_input() {
                            rejection_message = Some(std::mem::take(&mut workspace.message));
                            draining_input = true;
                            expected_fence = fence_picker_handoff();
                        }
                        let Some(effect) = effect else { continue; };
                        match effect {
                            Effect::Save { request, quit_after } => {
                                let tx = save_tx.clone();
                                let document = workspace.active_document_id();
                                let pane = workspace.active_pane();
                                tokio::spawn(async move {
                                    let saved = tokio::task::spawn_blocking(move || request.write()).await
                                        .map_err(io::Error::other).and_then(|r| r);
                                    let _ = tx.send((document, pane, saved, quit_after)).await;
                                });
                            }
                            Effect::SaveTabBuffer { document, request } => {
                                let tx = save_tx.clone();
                                let pane = workspace.active_pane();
                                tokio::spawn(async move {
                                    let saved = tokio::task::spawn_blocking(move || request.write()).await
                                        .map_err(io::Error::other).and_then(|r| r);
                                    let _ = tx.send((document, pane, saved, false)).await;
                                });
                            }
                            Effect::Terminal { document, keys } => {
                                if let Err(error) = terminals.send(document, keys) {
                                    workspace.message = error.into();
                                }
                            }
                            Effect::SwitchBranch(request) => {
                                let tx = branch_tx.clone();
                                tokio::task::spawn_blocking(move || { let _ = tx.blocking_send(request.run()); });
                            }
                            Effect::GitStage(request) => {
                                let tx = git_stage_tx.clone();
                                tokio::spawn(async move { let _ = tx.send(request.run().await).await; });
                            }
                            Effect::Format(request) => {
                                let tx = format_tx.clone();
                                tokio::spawn(async move { let _ = tx.send(request.run().await).await; });
                            }
                            Effect::Spell(request) => spell.request(request),
                            Effect::ToolHealth { id, tool } => queued_health = Some((id, tool)),
                            Effect::Search(request) => {
                                workspace.cancel_search_refreshes();
                                queued_search.push_back(request);
                            }
                            Effect::GitRead(request) => {
                                if let Some(task) = git_read_task.take() { task.abort(); }
                                let tx = git_read_tx.clone();
                                git_read_task = Some(tokio::spawn(async move { let _ = tx.send(request.run().await).await; }));
                            }
                            Effect::Picker(request) => queued_pickers.push(request),
                            Effect::Open(request) => {
                                workspace.guard_command_open();
                                spawn_open(request, open_tx.clone());
                            }
                            Effect::Nest(request) => spawn_nest(request, nest_tx.clone()),
                            Effect::Pi(request) => pi.request(request, &pi_tx, &mut workspace),
                            Effect::PiHistory(request) => queued_pi_history = Some(request),
                            Effect::GitDiff(request) => {
                                if let Some(previous) = diff_task.take() { previous.abort(); }
                                let tx = diff_tx.clone();
                                diff_task = Some(tokio::spawn(async move { let _ = tx.send(request.load(history_dir()).await).await; }));
                            }
                            Effect::Explorer(request) => {
                                let tx = explorer_tx.clone();
                                tokio::spawn(async move { let _ = tx.send(request.run().await).await; });
                            }
                            Effect::Lookup(request) => lsp.lookup(request),
                            Effect::Refactor(request) => lsp.refactor(request),
                            Effect::CheckRefactor(request) => {
                                let tx = refactor_check_tx.clone();
                                tokio::task::spawn_blocking(move || {
                                    let _ = tx.blocking_send(request.run(history_dir().as_deref()));
                                });
                            }
                            Effect::Completion(request) => lsp.completion(request, Instant::now()),
                            Effect::PathCompletion(request) => queued_path = Some(request),
                            Effect::Reload(request) => {
                                let tx = reload_tx.clone();
                                tokio::spawn(async move {
                                    let observation = tokio::task::spawn_blocking(move || request.read()).await
                                        .map_err(io::Error::other).and_then(|result| result);
                                    let _ = tx.send(observation).await;
                                });
                            }
                            Effect::Clipboard { copy: Some(text) } => {
                                workspace.finish_clipboard(session.copy_to_clipboard(&text).map(|()| None));
                            }
                            Effect::ImageClipboard(png) => {
                                workspace.finish_clipboard(session.copy_png_to_clipboard(&png).map(|()| None));
                            }
                            Effect::AttachImage(request) => {
                                let tx = image_tx.clone();
                                tokio::spawn(async move {
                                    let result = image_attachment::load(request.source).await;
                                    let _ = tx.send((request.id, result)).await;
                                });
                            }
                            Effect::SaveRename(request) => {
                                let tx = rename_tx.clone();
                                tokio::spawn(async move {
                                    let result = tokio::task::spawn_blocking(move || request.write()).await
                                        .map_err(io::Error::other).and_then(|r| r);
                                    let _ = tx.send(result).await;
                                });
                            }
                            Effect::ExportCopy { path, text } => {
                                let tx = clipboard_tx.clone();
                                tokio::spawn(async move {
                                    let result = tokio::task::spawn_blocking(move || clipboard::export(&path, &text)).await
                                        .map_err(io::Error::other).and_then(|r| r).map(|()| None);
                                    let _ = tx.send(result).await;
                                });
                            }
                            Effect::Clipboard { copy: None } => {
                                let tx = clipboard_tx.clone();
                                tokio::spawn(async move { let _ = tx.send(clipboard::paste().await).await; });
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }.await;
    workspace.cancel_search();
    if let Some(task) = coverage_task {
        task.abort();
    }
    if let Some(cancel) = syntax_cancel {
        cancel.store(1, Ordering::Relaxed);
    }
    drop(search_rx);
    stop.store(true, Ordering::Relaxed);
    drop(input_rx); // Releases a producer blocked by the bounded channel before joining it.
    let _ = input_worker.join();
    let restore = session.restore();
    if let Some(warning) = pi.shutdown(&mut pi_rx).await {
        eprintln!("den: {warning}");
    }
    if let Some(task) = ruff_task {
        task.abort();
    }
    spell.shutdown().await;
    lsp.quiesce().await;
    terminals.shutdown();
    lsp.shutdown().await;
    if let Some(dir) = position_dir {
        let positions = workspace.take_file_positions();
        if let Err(error) =
            tokio::task::spawn_blocking(move || file_position_store::merge(&dir, positions))
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
        {
            eprintln!("den: cannot save file positions: {error}");
        }
    }
    if let Some(dir) = jump_dir {
        let jumps = workspace.persisted_jumps();
        if let Err(error) = tokio::task::spawn_blocking(move || jump_store::merge(&dir, jumps))
            .await
            .map_err(io::Error::other)
            .and_then(|result| result)
        {
            eprintln!("den: cannot save jump history: {error}");
        }
    }
    if let Some(dir) = bookmark_dir {
        let changes = workspace.bookmark_changes();
        if let Err(error) =
            tokio::task::spawn_blocking(move || bookmark_store::merge(&dir, changes))
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
        {
            eprintln!("den: cannot save project bookmarks: {error}");
        }
    }
    if let Some(dir) = usage_dir {
        let delta = workspace.take_usage_delta();
        if let Err(error) = tokio::task::spawn_blocking(move || usage_store::merge(&dir, delta))
            .await
            .map_err(io::Error::other)
            .and_then(|result| result)
        {
            eprintln!("den: cannot save command usage: {error}");
        }
    }
    if let Some(dir) = command_history_dir {
        let submitted = workspace.take_command_history_delta();
        if let Err(error) =
            tokio::task::spawn_blocking(move || command_history_store::merge(&dir, submitted))
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
        {
            eprintln!("den: cannot save command history: {error}");
        }
    }
    if let Some(dir) = coverage_dir {
        let changes = workspace.take_coverage_changes();
        if let Err(error) =
            tokio::task::spawn_blocking(move || coverage_store::merge(&dir, changes))
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
        {
            eprintln!("den: cannot save explorations: {error}");
        }
    }
    if result.is_ok()
        && workspace.should_quit
        && let Some(store) = project_store
        && let Err(error) = tokio::task::spawn_blocking(move || store.save(&workspace))
            .await
            .map_err(io::Error::other)
            .and_then(|result| result)
    {
        eprintln!("den: cannot save workspace: {error}");
    }
    result.and(restore)
}
