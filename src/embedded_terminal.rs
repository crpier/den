//! Host PTY and Ghostty emulator. All blocking setup, child management, and
//! !Send Ghostty objects live on the session worker, not the editing thread.
use den::{
    editing::Input,
    workspace::{
        DocumentId, ShellCell, ShellCursorShape, ShellCursorStyle, ShellOutput, ShellScreen,
        ShellSize, ShellState, ShellViewport, TerminalProgram, Workspace,
    },
};
use libghostty_vt::{
    RenderState, Terminal, TerminalOptions,
    fmt::{Format, Formatter, FormatterOptions},
    render::{CellIterator, CursorVisualStyle, RowIterator},
    screen::{CellWide, Screen, TrackedGridRef},
    selection::Selection,
    style::Underline,
    terminal::{Mode, ModeKind, Point, PointCoordinate, PointSpace, ScrollViewport},
};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rustix::process::{Pid, Signal, getpgrp, kill_process, kill_process_group};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::OsStr,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc as wake;

const QUEUE_BYTES: usize = 256 * 1024;
const READ_CHUNK: usize = 8192;
// The pinned Ghostty C API measures the budget in bytes, not lines.
const SCROLLBACK_BYTES: usize = 4 * 1024 * 1024;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

pub struct Terminals {
    shell: Option<String>,
    sessions: BTreeMap<DocumentId, Session>,
}

struct Session {
    shared: Arc<Shared>,
    input: mpsc::SyncSender<Vec<Input>>,
    thread: Option<thread::JoinHandle<()>>,
}

struct Shared {
    size: Mutex<Option<ShellSize>>,
    output: Mutex<Option<Arc<ShellOutput>>>,
    screen: Mutex<Arc<ShellScreen>>,
    viewports: Mutex<BTreeSet<ShellViewport>>,
    history: Mutex<Arc<BTreeMap<ShellViewport, ShellScreen>>>,
    stopped: AtomicBool,
    exited: AtomicBool,
}

impl Terminals {
    pub fn new(shell: Option<String>) -> Self {
        Self {
            shell,
            sessions: BTreeMap::new(),
        }
    }

    pub fn sync(&mut self, workspace: &mut Workspace, wake: &wake::Sender<()>) {
        let buffers: BTreeMap<_, _> = workspace
            .terminal_programs()
            .map(|(id, program)| (id, program.clone()))
            .collect();
        // Discard the previous worker before accepting frames for a restart.
        self.sessions
            .retain(|id, _| buffers.contains_key(id) && !workspace.terminal_needs_start(*id));
        for (id, program) in buffers {
            let size = workspace.terminal_sizes().get(&id).copied();
            if let Some(size) = size
                && workspace.terminal_needs_start(id)
                && let std::collections::btree_map::Entry::Vacant(entry) = self.sessions.entry(id)
            {
                match Session::spawn(program, self.shell.clone(), size, wake.clone()) {
                    Ok(session) => {
                        entry.insert(session);
                    }
                    Err(error) => workspace.set_terminal_screen(
                        id,
                        status(
                            format!("Cannot start terminal worker: {error}"),
                            ShellState::Failed,
                        ),
                    ),
                }
            }
            if let Some(session) = self.sessions.get(&id) {
                *session.shared.size.lock().unwrap() = size;
                // Read the frame first: the worker publishes final output before
                // marking it finished. Install that text before positioning the
                // inspection caret on shell exit.
                let screen = session.shared.screen.lock().unwrap().clone();
                workspace.set_terminal_history_frames(
                    id,
                    session.shared.history.lock().unwrap().clone(),
                );
                let output = session.shared.output.lock().unwrap().clone();
                if let Some(output) = output {
                    workspace.set_terminal_output(id, output);
                }
                workspace.set_terminal_screen(id, screen);
            }
        }
    }

    pub fn request_viewports(&self, workspace: &Workspace) {
        for (&id, session) in &self.sessions {
            let mut requested = session.shared.viewports.lock().unwrap();
            if let Some(viewports) = workspace.terminal_viewports(id) {
                requested.clone_from(viewports);
            } else {
                requested.clear();
            }
        }
    }

    pub fn send(&self, id: DocumentId, keys: Vec<Input>) -> Result<(), &'static str> {
        let session = self.sessions.get(&id).ok_or("Terminal is not running")?;
        if session.shared.exited.load(Ordering::Acquire) {
            return Err("Terminal program has exited");
        }
        session.input.try_send(keys).map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "Terminal input is busy; try again",
            mpsc::TrySendError::Disconnected(_) => "Terminal program has exited",
        })
    }

    pub fn shutdown(&mut self) {
        for session in self.sessions.values() {
            session.shared.stopped.store(true, Ordering::Release);
        }
        self.sessions.clear();
    }
}

impl Session {
    fn spawn(
        program: TerminalProgram,
        shell: Option<String>,
        size: ShellSize,
        wake: wake::Sender<()>,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            size: Mutex::new(Some(size)),
            output: Mutex::new(None),
            screen: Mutex::new(status(
                if matches!(program, TerminalProgram::LazyGit(_)) {
                    "Starting LazyGit…"
                } else {
                    "Starting shell…"
                },
                ShellState::Running,
            )),
            viewports: Mutex::default(),
            history: Mutex::default(),
            stopped: AtomicBool::new(false),
            exited: AtomicBool::new(false),
        });
        let (input, rx) = mpsc::sync_channel(64);
        let worker = shared.clone();
        let thread = thread::Builder::new()
            .name("den-shell".into())
            .spawn(move || {
                if let Err(error) = run(&program, shell.as_deref(), size, &worker, &rx, &wake) {
                    *worker.screen.lock().unwrap() =
                        status(format!("Terminal failed: {error}"), ShellState::Failed);
                }
                let _ = wake.try_send(());
            })?;
        Ok(Self {
            shared,
            input,
            thread: Some(thread),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

fn status(message: impl Into<String>, state: ShellState) -> Arc<ShellScreen> {
    Arc::new(ShellScreen {
        status: Some(message.into()),
        state,
        ..ShellScreen::default()
    })
}

struct Pty {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl Drop for Pty {
    fn drop(&mut self) {
        // The forked session leader and foreground process group are owned by
        // this PTY. Avoid signalling the editor's process group, even on failure.
        let running = matches!(self.child.try_wait(), Ok(None));
        let child_pid = running
            .then(|| self.child.process_id())
            .flatten()
            .and_then(|pid| i32::try_from(pid).ok());
        for raw in [self.master.process_group_leader(), child_pid]
            .into_iter()
            .flatten()
        {
            if let Some(group) = Pid::from_raw(raw)
                && raw > 1
                && group != getpgrp()
            {
                let _ = kill_process_group(group, Signal::HUP);
            }
        }
        if !wait_for_exit(self.child.as_mut(), Duration::from_millis(60))
            && let Some(pid) = child_pid.and_then(Pid::from_raw)
        {
            let _ = kill_process(pid, Signal::KILL);
            wait_for_exit(self.child.as_mut(), Duration::from_millis(100));
        }
    }
}

fn wait_for_exit(child: &mut dyn Child, amount: Duration) -> bool {
    let deadline = Instant::now() + amount;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(4));
    }
    true
}

fn pty_size(size: ShellSize) -> PtySize {
    PtySize {
        cols: size.cols,
        rows: size.rows,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn resolve_shell(configured: Option<&str>, path: Option<&OsStr>) -> io::Result<PathBuf> {
    let executable = |path: &Path| {
        path.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    };
    let on_path = |name: &str| {
        path.into_iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join(name))
            .find(|candidate| executable(candidate))
    };
    let selected = if let Some(name) = configured {
        let selected = if name.contains('/') {
            let path = Path::new(name);
            executable(path).then(|| path.to_owned())
        } else {
            on_path(name)
        };
        selected.ok_or_else(|| {
            io::Error::other(format!(
                "Configured shell {name:?} is not executable or was not found"
            ))
        })?
    } else {
        on_path("fish").or_else(|| on_path("bash")).ok_or_else(|| {
            io::Error::other(
                "No terminal shell found: install fish or bash, or set shell in Den's config.toml",
            )
        })?
    };
    // Resolve relative PATH entries and configured paths before changing the child's cwd.
    std::path::absolute(selected)
}

fn run(
    kind: &TerminalProgram,
    configured_shell: Option<&str>,
    size: ShellSize,
    shared: &Shared,
    input: &mpsc::Receiver<Vec<Input>>,
    wake: &wake::Sender<()>,
) -> Result<(), Box<dyn std::error::Error>> {
    let lazygit = matches!(kind, TerminalProgram::LazyGit(_));
    let program = if lazygit {
        resolve_shell(Some("lazygit"), std::env::var_os("PATH").as_deref()).map_err(|_| {
            io::Error::other("Cannot launch lazygit; :health lazygit; use Space gd for Git changes")
        })?
    } else {
        resolve_shell(configured_shell, std::env::var_os("PATH").as_deref())?
    };
    let pair = native_pty_system().openpty(pty_size(size))?;
    // Unix dup'd reader/writer descriptors share the master's file status.
    // Nonblocking I/O lets this worker resize, render and stop even if a child
    // is flooding output or not reading input.
    let fd = pair
        .master
        .as_raw_fd()
        .ok_or_else(|| io::Error::other("PTY has no Unix master fd"))?;
    let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
    fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    let mut command = CommandBuilder::new(&program);
    if !lazygit {
        command.env("SHELL", &program);
        // Fish can emit cursor styles without inheriting a misleading outer
        // terminal identity. Its key bindings and shapes still come from Fish.
        if program.file_name() == Some(OsStr::new("fish"))
            && std::env::var_os("fish_vi_force_cursor").is_none()
        {
            command.env("fish_vi_force_cursor", "1");
        }
    }
    let cwd = match kind {
        TerminalProgram::Shell => std::env::current_dir()?,
        TerminalProgram::Project(root) | TerminalProgram::LazyGit(root) => root.clone(),
    };
    if !cwd.is_dir() {
        return Err(io::Error::other("shell directory is no longer available").into());
    }
    command.cwd(cwd);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    for key in [
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
        "KITTY_WINDOW_ID",
        "GHOSTTY_RESOURCES_DIR",
    ] {
        command.env_remove(key);
    }
    let child = pair.slave.spawn_command(command).map_err(|error| {
        io::Error::other(format!(
            "Cannot launch {}: {error}",
            program.to_string_lossy()
        ))
    })?;
    drop(pair.slave);
    let mut pty = Pty {
        master: pair.master,
        child,
    };
    let mut reader = pty.master.try_clone_reader()?;
    let mut writer = pty.master.take_writer()?;
    let queued = RefCell::new(VecDeque::new());
    let mut terminal = Terminal::new(TerminalOptions {
        cols: size.cols,
        rows: size.rows,
        max_scrollback: SCROLLBACK_BYTES,
    })?;
    terminal.on_pty_write(|_, data| {
        let mut output = queued.borrow_mut();
        if output.len() + data.len() <= QUEUE_BYTES {
            output.extend(data);
        }
    })?;
    let mut renderer = Renderer::new()?;
    let mut dimensions = size;
    let mut was_visible = false;
    let mut dirty = true;
    let mut next_frame = Instant::now();
    let mut output_due = Instant::now();
    let mut output_dirty = true;
    let mut output = OutputTracker::default();
    let mut painted_history = BTreeSet::new();
    let mut exit_status = None;
    let mut finishing_since = None;
    let mut buf = [0; READ_CHUNK];
    loop {
        if shared.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let visible = *shared.size.lock().unwrap();
        if let Some(size) = visible
            && size != dimensions
        {
            pty.master.resize(pty_size(size))?;
            terminal.resize(size.cols, size.rows, 0, 0)?;
            if dimensions.cols != size.cols {
                output.anchors.clear();
            }
            dimensions = size;
            dirty = true;
        }
        dirty |= visible.is_some() && !was_visible;
        was_visible = visible.is_some();

        let mut eof = false;
        for _ in 0..2 {
            // Give automatic terminal replies enough headroom before draining
            // more program output, and don't starve key input or resize.
            if queued.borrow().len() > QUEUE_BYTES - READ_CHUNK * 2 {
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    terminal.vt_write(&buf[..n]);
                    dirty = true;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => {
                    eof = true;
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
        // EOF can precede waitpid, and descendants can keep the PTY open
        // after the shell exits. Give the other side a bounded time to settle.
        if exit_status.is_none() {
            exit_status = pty.child.try_wait()?;
        }
        if eof || exit_status.is_some() {
            finishing_since.get_or_insert_with(Instant::now);
        }
        if (eof && exit_status.is_some())
            || finishing_since.is_some_and(|time| time.elapsed() > Duration::from_millis(80))
        {
            if !lazygit && exit_status.as_ref().is_some_and(|status| status.success()) {
                *shared.screen.lock().unwrap() = status("Shell exited", ShellState::Exited);
                shared.exited.store(true, Ordering::Release);
                return Ok(());
            }
            output.publish(&terminal, shared);
            let mut screen = renderer.snapshot(&terminal)?;
            screen.viewport = output.live_viewport(&terminal);
            if lazygit && exit_status.as_ref().is_some_and(|status| status.success()) {
                screen.state = ShellState::Exited;
                screen.status = Some("LazyGit exited · :bd to close".into());
            } else {
                screen.state = ShellState::Failed;
                let reason = exit_status.map_or_else(
                    || "Terminal closed without exit status".into(),
                    |status| status.to_string(),
                );
                screen.status = Some(format!("{reason} · :restart"));
            }
            *shared.screen.lock().unwrap() = Arc::new(screen);
            shared.exited.store(true, Ordering::Release);
            let _ = wake.try_send(());
            drop(reader);
            drop(writer);
            drop(pty);
            // The output is still a loaded buffer after the job exits.
            painted_history.clear();
            while !shared.stopped.load(Ordering::Acquire) {
                if renderer.history(&mut terminal, &output, shared, &mut painted_history, false)? {
                    let _ = wake.try_send(());
                }
                thread::sleep(Duration::from_millis(16));
            }
            return Ok(());
        }
        output_dirty |= dirty;
        if visible.is_some()
            && output_dirty
            && (Instant::now() >= output_due || output.origin(&terminal).is_none())
        {
            if output.publish(&terminal, shared) {
                let _ = wake.try_send(());
            }
            output_dirty = false;
            output_due = Instant::now() + Duration::from_millis(50);
        }
        let repaint = visible.is_some() && dirty && Instant::now() >= next_frame;
        if repaint {
            let mut screen = renderer.snapshot(&terminal)?;
            screen.viewport = output.live_viewport(&terminal);
            *shared.screen.lock().unwrap() = Arc::new(screen);
            let _ = wake.try_send(());
            dirty = false;
            next_frame = Instant::now() + FRAME_INTERVAL;
        }
        if visible.is_some()
            && renderer.history(
                &mut terminal,
                &output,
                shared,
                &mut painted_history,
                repaint,
            )?
        {
            let _ = wake.try_send(());
        }
        {
            let mut bytes = queued.borrow_mut();
            if !bytes.is_empty() {
                match writer.write(bytes.as_slices().0) {
                    Ok(n) => {
                        bytes.drain(..n);
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) if error.raw_os_error() == Some(nix::errno::Errno::EIO as i32) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let delay = if visible.is_some() {
            Duration::from_millis(8)
        } else {
            Duration::from_millis(25)
        };
        if queued.borrow().len() <= QUEUE_BYTES - (64 * 1024 + 32) {
            match input.recv_timeout(delay) {
                Ok(keys) => {
                    for key in keys {
                        queued.borrow_mut().extend(encode(key, &terminal));
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        } else {
            thread::sleep(delay);
        }
    }
}

#[derive(Default)]
struct OutputTracker {
    screen: Option<Screen>,
    epoch: u64,
    // A handful of pins are enough to locate the overlap when the oldest
    // rows are pruned; pinning every row would slow down the emulator.
    anchors: Vec<(i64, TrackedGridRef)>,
    buffer: Vec<u8>,
}

impl OutputTracker {
    fn origin(&self, terminal: &Terminal<'_, '_>) -> Option<i64> {
        if self.screen != terminal.active_screen().ok() {
            return None;
        }
        self.anchors.iter().find_map(|(row, pin)| {
            let point = pin.point(PointSpace::Screen).ok()??;
            Some(row - i64::from(point.y))
        })
    }

    fn live_viewport(&self, terminal: &Terminal<'_, '_>) -> Option<ShellViewport> {
        let top = terminal
            .total_rows()
            .ok()?
            .saturating_sub(usize::from(terminal.rows().ok()?));
        Some(ShellViewport {
            epoch: self.epoch,
            row: self.origin(terminal)? + top as i64,
        })
    }

    fn publish(&mut self, terminal: &Terminal<'_, '_>, shared: &Shared) -> bool {
        let Some((first, last, text)) = retained_text(terminal, &mut self.buffer) else {
            return false;
        };
        let origin = self.origin(terminal).unwrap_or_else(|| {
            self.epoch = self.epoch.wrapping_add(1);
            0
        });
        self.screen = terminal.active_screen().ok();
        self.anchors.clear();
        for step in 0..=4 {
            let y = first + (last - first) * step / 4;
            if let Ok(pin) = terminal.track_grid_ref(Point::Screen(PointCoordinate { x: 0, y })) {
                self.anchors.push((origin + i64::from(y), pin));
            }
        }
        let first_row = origin + i64::from(first);
        let mut output = shared.output.lock().unwrap();
        if output.as_ref().is_some_and(|old| {
            old.epoch == self.epoch && old.first_row == first_row && old.text == text
        }) {
            return false;
        }
        *output = Some(Arc::new(ShellOutput {
            epoch: self.epoch,
            first_row,
            text,
        }));
        true
    }
}

fn retained_text(terminal: &Terminal<'_, '_>, output: &mut Vec<u8>) -> Option<(u32, u32, String)> {
    // Restrict to the active screen including history, not just the viewport.
    let last = u32::try_from(terminal.total_rows().ok()?.checked_sub(1)?).ok()?;
    let right = terminal.cols().ok()?.checked_sub(1)?;
    output.resize(2 * 1024 * 1024, 0);
    let mut first = 0;
    loop {
        let selection = Selection::new(
            terminal
                .grid_ref(Point::Screen(PointCoordinate { x: 0, y: first }))
                .ok()?,
            terminal
                .grid_ref(Point::Screen(PointCoordinate { x: right, y: last }))
                .ok()?,
            false,
        );
        let mut formatter = Formatter::new(
            terminal,
            FormatterOptions::new()
                .with_format(Format::Plain)
                .with_trim(true)
                .with_selection(&selection),
        )
        .ok()?;
        if let Ok(len) = formatter.format_buf(output) {
            let mut text = String::from_utf8_lossy(&output[..len]).into_owned();
            // The formatter elides trailing blank rows. Keep text line indices
            // in the same coordinate space as the styled terminal cells.
            let breaks = text.bytes().filter(|&byte| byte == b'\n').count();
            let expected = (last - first) as usize;
            let padding = expected.saturating_sub(breaks);
            if text.len() + padding <= output.len() {
                text.extend(std::iter::repeat_n('\n', padding));
                return Some((first, last, text));
            }
        }
        if first == last {
            return None;
        }
        first += (last - first).div_ceil(2);
    }
}

fn encode(input: Input, terminal: &Terminal<'_, '_>) -> Vec<u8> {
    let sequence: &[u8] = match input {
        Input::Char(c) => return c.to_string().into_bytes(),
        Input::Control(c) => {
            let c = c.to_ascii_uppercase();
            return if ('@'..='_').contains(&c) {
                vec![c as u8 & 0x1f]
            } else {
                vec![]
            };
        }
        Input::Paste(text) => {
            let text: String = text
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'))
                .collect();
            return if terminal.mode(Mode::BRACKETED_PASTE).unwrap_or(false) {
                format!("\x1b[200~{text}\x1b[201~").into_bytes()
            } else {
                text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
            };
        }
        Input::Up | Input::Down | Input::Right | Input::Left | Input::Home | Input::End => {
            let mode = terminal.mode(Mode::new(1, ModeKind::Dec)).unwrap_or(false);
            return vec![
                0x1b,
                if mode { b'O' } else { b'[' },
                match input {
                    Input::Up => b'A',
                    Input::Down => b'B',
                    Input::Right => b'C',
                    Input::Left => b'D',
                    Input::Home => b'H',
                    _ => b'F',
                },
            ];
        }
        Input::Enter => b"\r",
        Input::Escape => b"\x1b",
        Input::Backspace => b"\x7f",
        Input::Delete => b"\x1b[3~",
        Input::Tab => b"\t",
    };
    sequence.to_vec()
}

struct Renderer {
    screen: RenderState<'static>,
    rows: RowIterator<'static>,
    cells: CellIterator<'static>,
}

impl Renderer {
    fn new() -> libghostty_vt::error::Result<Self> {
        Ok(Self {
            screen: RenderState::new()?,
            rows: RowIterator::new()?,
            cells: CellIterator::new()?,
        })
    }

    fn history(
        &mut self,
        terminal: &mut Terminal<'static, '_>,
        output: &OutputTracker,
        shared: &Shared,
        painted: &mut BTreeSet<ShellViewport>,
        refresh: bool,
    ) -> libghostty_vt::error::Result<bool> {
        let requested = {
            let viewports = shared.viewports.lock().unwrap();
            if *painted == *viewports && (!refresh || viewports.is_empty()) {
                return Ok(false);
            }
            viewports.clone()
        };
        let mut frames = BTreeMap::new();
        if let (Some(live), Some(origin)) =
            (output.live_viewport(terminal), output.origin(terminal))
        {
            for &viewport in &requested {
                if viewport.epoch != live.epoch || !(origin..=live.row).contains(&viewport.row) {
                    continue;
                }
                terminal.scroll_viewport(ScrollViewport::Row((viewport.row - origin) as usize));
                let snapshot = self.snapshot(terminal);
                terminal.scroll_viewport(ScrollViewport::Bottom);
                frames.insert(viewport, snapshot?);
            }
        }
        *painted = requested;
        *shared.history.lock().unwrap() = Arc::new(frames);
        Ok(true)
    }

    fn snapshot(
        &mut self,
        terminal: &Terminal<'static, '_>,
    ) -> libghostty_vt::error::Result<ShellScreen> {
        let snapshot = self.screen.update(terminal)?;
        let cursor = if snapshot.cursor_visible()? {
            snapshot.cursor_viewport()?.map(|p| (p.x, p.y))
        } else {
            None
        };
        let mut rows = Vec::new();
        let mut iter = self.rows.update(&snapshot)?;
        let mut text = String::new();
        while let Some(row) = iter.next() {
            let mut line = Vec::new();
            let mut cells = self.cells.update(row)?;
            while let Some(cell) = cells.next() {
                text.clear();
                cell.graphemes_utf8(&mut text)?;
                let style = cell.style()?;
                let width = if cell.raw_cell()?.wide()? == CellWide::Wide {
                    2
                } else {
                    1
                };
                line.push(ShellCell {
                    text: if style.invisible {
                        String::new()
                    } else {
                        text.clone()
                    },
                    width,
                    fg: cell.fg_color()?.map(|c| [c.r, c.g, c.b]),
                    bg: cell.bg_color()?.map(|c| [c.r, c.g, c.b]),
                    bold: style.bold,
                    italic: style.italic,
                    underline: style.underline != Underline::None,
                    inverse: style.inverse,
                    dim: style.faint,
                });
            }
            rows.push(line);
        }
        Ok(ShellScreen {
            rows,
            cursor,
            program_cursor: Some((terminal.cursor_x()?, terminal.cursor_y()?)),
            cursor_style: ShellCursorStyle {
                shape: match snapshot.cursor_visual_style()? {
                    CursorVisualStyle::Bar => ShellCursorShape::Bar,
                    CursorVisualStyle::Underline => ShellCursorShape::Underline,
                    // DECSCUSR has no hollow block request.
                    _ => ShellCursorShape::Block,
                },
                blinking: snapshot.cursor_blinking()?,
            },
            ..ShellScreen::default()
        })
    }
}
