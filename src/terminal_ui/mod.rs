//! Ratatui presentation and Termina input. No document mutations live here.
use crate::{
    document::{Document, Severity},
    editing::{Input, Mode, columns::cell_width, motions::visible_bracket_pair, showcmd},
    lsp::Progress,
    syntax::{self, Syntax},
    theme::{Theme, ThemeColor},
    workspace::{
        DocumentView, GitChanges, GitSign, InputOwner, Picker, PreviewContent, PromptView,
        ShellCursorShape, TAB_WIDTH, Viewport, Workspace, coverage::FileCoverage, display_width,
    },
};
use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use ratatui::{
    Frame, Terminal,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use ratatui_termina::{
    TerminaBackend,
    termina::{
        self, Event, PlatformTerminal, Terminal as _,
        escape::csi::{Csi, Cursor},
        event::{KeyCode, KeyEventKind, Modifiers},
        style::CursorStyle,
    },
};
use std::{
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

mod buffer_row;
mod completion;
mod coverage;
mod diagnostics;
mod git_diff;
mod history;
mod image_preview;
mod indent_guides;
mod picker;
mod preview;
mod progress;
mod spell;
#[cfg(test)]
mod tests;
mod toast;
mod virtual_text;

pub use ratatui_termina::termina::EventReader;
pub type AppTerminal = Terminal<TerminaBackend<PlatformTerminal>>;

mod pi;
mod pi_queue;
mod pi_status;
mod pictures;

const SETUP: &[u8] = b"\x1b[?1049h\x1b[H\x1b[2J\x1b[?2004h\x1b[?1004h\x1b[>1u";
const CLEANUP: &[u8] = b"\x1b[<u\x1b[?1004l\x1b[?2004l\x1b[0m\x1b[?25h\x1b[?1049l\x1b[0 q";

/// Restores the terminal state, including the cursor style, on errors too.
pub struct TerminalSession {
    terminal: AppTerminal,
    active: Arc<AtomicBool>,
    cursor_style: CursorStyle,
    toast: Option<toast::Toast>,
    picture_graphics: bool,
    pictures: Vec<pictures::Placement>,
    image_cache: image_preview::Cache,
    playback: pictures::Playback,
    active_guide: indent_guides::ActiveGuide,
}
impl TerminalSession {
    pub fn new() -> io::Result<(Self, EventReader)> {
        let output = PlatformTerminal::new()?;
        let events = output.event_reader();
        let mut session = Self {
            terminal: Terminal::new(TerminaBackend::new(output))?,
            active: Arc::new(AtomicBool::new(false)),
            cursor_style: CursorStyle::Default,
            toast: None,
            picture_graphics: pictures::supported(),
            pictures: Vec::new(),
            image_cache: image_preview::Cache::default(),
            playback: pictures::Playback::default(),
            active_guide: indent_guides::ActiveGuide::default(),
        };
        let active = session.active.clone();
        let output = session.terminal.backend_mut().terminal_mut();
        output.set_panic_hook(move |out| {
            if active.swap(false, Ordering::SeqCst) {
                let _ = out.write_all(CLEANUP);
                let _ = out.flush();
            }
        });
        output.enter_raw_mode()?;
        session.active.store(true, Ordering::SeqCst);
        output.write_all(SETUP)?;
        output.flush()?;
        Ok((session, events))
    }
    pub fn remember_image(
        &mut self,
        image: &crate::document::ImageReference,
        thumbnail: Arc<[u8]>,
        preview: Arc<[u8]>,
    ) {
        self.image_cache.remember(image, thumbnail, preview);
    }

    /// Retire the displayed notice before dispatching fresh input. Feedback
    /// produced by that input is still collected on the next draw.
    pub fn dismiss_toast(&mut self) {
        self.toast = None;
    }

    /// Submit text to the outer terminal's clipboard; Termina discards OSC 5522 replies.
    pub fn copy_to_clipboard(&mut self, text: &str) -> io::Result<()> {
        if text.len() > crate::workspace::CLIPBOARD_COPY_LIMIT {
            return Err(io::Error::other(crate::workspace::CLIPBOARD_COPY_TOO_LARGE));
        }
        self.copy_clipboard_bytes(b"text/plain", text.as_bytes())
    }

    pub fn copy_png_to_clipboard(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(io::Error::other("Image clipboard copy exceeds 4 MiB"));
        }
        self.copy_clipboard_bytes(b"image/png", bytes)
    }

    fn copy_clipboard_bytes(&mut self, mime: &[u8], bytes: &[u8]) -> io::Result<()> {
        let output = self.terminal.backend_mut().terminal_mut();
        // Keep each base64 payload at most 4096 bytes. A multiple of three raw
        // bytes means only the last chunk can have padding, as required by OSC 5522.
        const CHUNK_BYTES: usize = 3 * 1024;
        let mime = Base64Display::new(mime, &STANDARD);
        output.write_all(b"\x1b]5522;type=write\x1b\\")?;
        for chunk in bytes.chunks(CHUNK_BYTES) {
            let data = Base64Display::new(chunk, &STANDARD);
            write!(output, "\x1b]5522;type=wdata:mime={mime};{data}\x1b\\")?;
        }
        output.write_all(b"\x1b]5522;type=wdata\x1b\\")?;
        output.flush()
    }

    pub fn toast_deadline(&self) -> Option<Instant> {
        self.toast.as_ref().map(toast::Toast::deadline)
    }

    pub fn draw(
        &mut self,
        workspace: &mut Workspace,
        theme: &Theme,
        syntax: &mut Syntax,
        progress: Option<&Progress>,
    ) -> io::Result<Option<Instant>> {
        let cursor_style = active_cursor_style(workspace);
        if self.cursor_style != cursor_style {
            let output = self.terminal.backend_mut().terminal_mut();
            write!(output, "{}", Csi::Cursor(Cursor::CursorStyle(cursor_style)))?;
            self.cursor_style = cursor_style;
        }
        let now = Instant::now();
        let feedback = workspace.take_feedback();
        let tip = workspace.take_shortcut_tip();
        let compaction = workspace.take_pi_compaction_toast();
        if workspace.search_prompt_feedback().is_some()
            && self
                .toast
                .as_ref()
                .is_some_and(|toast| toast.kind == toast::Kind::Feedback)
        {
            self.toast = None;
        }
        let feedback = if workspace.search_prompt_feedback().is_some() {
            String::new()
        } else if feedback.is_empty() {
            // Compaction diagnostics have already been recorded by the workspace.
            compaction.unwrap_or_default()
        } else {
            feedback
        };
        if let Some(toast) = toast::command_feedback(feedback, tip, now) {
            self.toast = Some(toast);
        }
        if let Some((generation, sequence)) = workspace.take_pi_question_toast() {
            self.toast = Some(toast::Toast::new(
                "Pi needs an answer · Space Space q".into(),
                toast::Kind::PiQuestion {
                    generation,
                    sequence,
                },
                now,
                Duration::from_secs(4),
            ));
        }
        if self.toast.as_ref().is_some_and(|toast| {
            if let toast::Kind::PiQuestion {
                generation,
                sequence,
            } = toast.kind
                && !workspace.pi_question_toast_is_current(generation, sequence)
            {
                return true;
            }
            toast.text_at(now).is_none_or(|text| {
                toast.kind == toast::Kind::Feedback && workspace.coverage_feedback_stale(text)
            })
        }) {
            self.toast = None;
        }
        let toast = self
            .toast
            .as_ref()
            .and_then(|toast| Some((toast.text_at(now)?, toast.kind)));
        workspace.set_picture_graphics(self.picture_graphics);
        self.image_cache.prune();
        let image_graphics = self.picture_graphics.then(|| image_preview::Graphics {
            cache: &self.image_cache,
            cell_aspect: self
                .terminal
                .backend_mut()
                .terminal_mut()
                .get_dimensions()
                .ok()
                .and_then(image_preview::cell_aspect)
                .unwrap_or(0.5),
        });
        let mut placements = Vec::new();
        self.terminal.draw(|frame| {
            render_frame_with_decorations(
                frame,
                workspace,
                theme,
                Some(syntax),
                toast,
                progress.map(|p| (p, now)),
                FrameDecorations {
                    pictures: Some(&mut placements),
                    image_graphics,
                    active_guide: Some((&mut self.active_guide, now)),
                },
            );
            pictures::hide_overlays(&mut placements, frame.buffer_mut(), theme.background.into());
        })?;
        let next_frame = self.playback.select_frames(&mut placements, now);
        pictures::update(
            self.terminal.backend_mut().terminal_mut(),
            &mut self.pictures,
            placements,
        )?;
        syntax.end_frame();
        Ok(progress
            .and_then(|p| progress::deadline(p, now))
            .into_iter()
            .chain(workspace.prefix_deadline().filter(|at| *at > now))
            .chain(self.active_guide.deadline())
            .chain(next_frame)
            .min())
    }

    pub fn restore(&mut self) -> io::Result<()> {
        let output = self.terminal.backend_mut().terminal_mut();
        let result = if self.active.swap(false, Ordering::SeqCst) {
            let clear = pictures::clear(output, self.pictures.len());
            let cleanup = output.write_all(CLEANUP).and_then(|()| output.flush());
            clear.and(cleanup)
        } else {
            Ok(())
        };
        let cooked = output.enter_cooked_mode();
        result.and(cooked)
    }
}
impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn active_cursor_style(workspace: &Workspace) -> CursorStyle {
    let input = workspace.focused_input();
    if input.owner == InputOwner::Terminal
        && let Some(screen) = workspace.terminal_screen(workspace.active_document_id())
    {
        return match (screen.cursor_style.shape, screen.cursor_style.blinking) {
            (ShellCursorShape::Block, false) => CursorStyle::SteadyBlock,
            (ShellCursorShape::Block, true) => CursorStyle::BlinkingBlock,
            (ShellCursorShape::Bar, false) => CursorStyle::SteadyBar,
            (ShellCursorShape::Bar, true) => CursorStyle::BlinkingBar,
            (ShellCursorShape::Underline, false) => CursorStyle::SteadyUnderline,
            (ShellCursorShape::Underline, true) => CursorStyle::BlinkingUnderline,
        };
    }
    match input.mode {
        _ if input.awaits_motion_or_replacement => CursorStyle::SteadyUnderline,
        Mode::Insert => CursorStyle::SteadyBar,
        _ => CursorStyle::SteadyBlock,
    }
}

pub enum FrontendEvent {
    Input(Input),
    FocusIn,
    Resize,
}
pub fn is_key_repeat(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Repeat)
}

pub fn translate(event: Event) -> Option<FrontendEvent> {
    use Input as K;
    let input = match event {
        Event::WindowResized(_) => return Some(FrontendEvent::Resize),
        Event::FocusIn => return Some(FrontendEvent::FocusIn),
        Event::Paste(text) => K::Paste(text),
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            let unsupported =
                Modifiers::ALT | Modifiers::SUPER | Modifiers::HYPER | Modifiers::META;
            if key.modifiers.intersects(unsupported) {
                return None;
            }
            if key.modifiers.contains(Modifiers::CONTROL) {
                match key.code {
                    // Ctrl-6 and Ctrl-^ share legacy byte 0x1e. Preserve that byte in shells.
                    KeyCode::Char('6') => K::Control('^'),
                    KeyCode::Enter => K::Control('\r'),
                    // Termina represents legacy 0x1f (Ctrl-/ or Ctrl-_) as Ctrl-7.
                    KeyCode::Char('7') => K::Control('_'),
                    KeyCode::Char(c) => K::Control(c.to_ascii_lowercase()),
                    _ => return None,
                }
            } else {
                match key.code {
                    KeyCode::Char(c) => K::Char(c),
                    KeyCode::Escape => K::Escape,
                    KeyCode::Enter => K::Enter,
                    KeyCode::Backspace => K::Backspace,
                    KeyCode::Delete => K::Delete,
                    KeyCode::Tab => K::Tab,
                    KeyCode::Left => K::Left,
                    KeyCode::Right => K::Right,
                    KeyCode::Up => K::Up,
                    KeyCode::Down => K::Down,
                    KeyCode::Home => K::Home,
                    KeyCode::End => K::End,
                    _ => return None,
                }
            }
        }
        _ => return None,
    };
    Some(FrontendEvent::Input(input))
}

impl From<ThemeColor> for Color {
    fn from(color: ThemeColor) -> Self {
        match color {
            ThemeColor::Terminal => Color::Reset,
            ThemeColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
        }
    }
}

pub fn render(frame: &mut Frame, workspace: &mut Workspace) {
    render_with_theme(frame, workspace, &Theme::MACCHIATO);
}

pub fn render_with_theme(frame: &mut Frame, workspace: &mut Workspace, theme: &Theme) {
    let message = workspace.message.clone();
    let toast = (!message.is_empty()).then_some((message.as_str(), toast::Kind::Feedback));
    render_frame(frame, workspace, theme, None, toast, None);
}

fn render_frame(
    frame: &mut Frame,
    workspace: &mut Workspace,
    theme: &Theme,
    syntax: Option<&mut Syntax>,
    toast: Option<(&str, toast::Kind)>,
    progress: Option<(&Progress, Instant)>,
) {
    render_frame_with_decorations(
        frame,
        workspace,
        theme,
        syntax,
        toast,
        progress,
        FrameDecorations::default(),
    );
}

#[derive(Default)]
struct FrameDecorations<'a> {
    pictures: Option<&'a mut Vec<pictures::Placement>>,
    image_graphics: Option<image_preview::Graphics<'a>>,
    active_guide: Option<(&'a mut indent_guides::ActiveGuide, Instant)>,
}

fn render_frame_with_decorations(
    frame: &mut Frame,
    workspace: &mut Workspace,
    theme: &Theme,
    mut syntax: Option<&mut Syntax>,
    toast: Option<(&str, toast::Kind)>,
    progress: Option<(&Progress, Instant)>,
    FrameDecorations {
        mut pictures,
        image_graphics,
        mut active_guide,
    }: FrameDecorations<'_>,
) {
    let area = frame.area();
    workspace.begin_confirmation_frame(area.width, area.height);
    if area.width == 0 || area.height == 0 {
        if let Some(picker) = workspace.picker_mut() {
            picker.layout_results(0);
        }
        if let Some((guide, _)) = active_guide {
            guide.finish_frame();
        }
        return;
    }
    let buffer_row = u16::from(
        area.height >= 3
            && (workspace.tab_count() > 1 || workspace.open_buffers().nth(1).is_some()),
    );
    let body = Rect::new(
        area.x,
        area.y + buffer_row,
        area.width,
        area.height - 1 - buffer_row,
    );
    let panes = workspace.layout_panes(body.width, body.height);
    workspace.layout_report(usize::from(body.width));
    frame.buffer_mut().set_style(
        area,
        Style::default()
            .fg(theme.foreground.into())
            .bg(theme.background.into()),
    );
    if buffer_row != 0 {
        buffer_row::paint(
            frame,
            Rect::new(area.x, area.y, area.width, 1),
            workspace,
            theme,
        );
    }
    let active = workspace.active_pane();
    let history = workspace.history_selection;
    let report_label = workspace.active_report().map(|(label, _, _)| label);
    let yank = workspace.yank_shape(active).cloned();
    let surround = workspace.surround_preview();
    let input = workspace.focused_input();
    let owner = input.owner;
    let mode = input.mode;
    let window_modal = input.uses_window_modal();
    let bracket_mode = window_modal.then_some(mode);
    let search_prompt = matches!(input.prompt_prefix, Some('/' | '?'));
    let detached = input.detached;
    let detached_search = detached && search_prompt;
    let quickfix = workspace.quickfix_focused();
    let queue_focused = workspace.pi_queue_focused();
    let shell_input = workspace.terminal_input_mode();
    let reading_diff = workspace.diff_tool_focus();
    let diff_tree = workspace.diff_tree_focused();
    let tree_search = search_prompt && workspace.tree_search_prompt();
    let focused_reader = workspace
        .preview()
        .is_some_and(|preview| preview.comparison.is_some());
    let position = (!shell_input).then(|| {
        let (line, column) = workspace.detached_text().map_or_else(
            || (workspace.cursor_line(), workspace.cursor_column()),
            |buffer| (buffer.cursor_line(), buffer.cursor_column()),
        );
        format!("{}:{}", line + 1, column + 1)
    });
    let status_width = position.as_ref().map_or(area.width, |at| {
        area.width.saturating_sub(at.len() as u16 + 1)
    });
    let pending_keys = showcmd::suffix(input.pending_keys, usize::from(status_width)).to_owned();
    let mode_label = input_mode_label(mode, status_width);
    let grep_label;
    let prompt_label = match input.prompt_prefix {
        Some('*' | '+') => {
            grep_label = workspace.grep_prompt_label();
            Some(grep_label.as_str())
        }
        Some('/' | '?') if tree_search => Some("TREE SEARCH"),
        Some('/' | '?') => Some("SEARCH"),
        Some(':') if workspace.reviewing_substitution() => Some("SUBSTITUTE"),
        Some(':') => Some(input_mode_label(Mode::Command, status_width)),
        Some('R') => Some("RENAME"),
        _ => None,
    };
    let label = if let Some(label) = prompt_label {
        if usize::from(status_width) < label.len() + mode_label.len() + 4 {
            mode_label.to_owned()
        } else {
            format!("{label} · {mode_label}")
        }
    } else {
        match owner {
            InputOwner::Terminal => "TERMINAL INPUT",
            InputOwner::ExplorationDialog if input.prompt_prefix.is_none() => "EXPLORATION",
            InputOwner::Report => report_label.unwrap_or(mode_label),
            InputOwner::History => "HISTORY",
            InputOwner::PiImagePreview => "IMAGE PREVIEW",
            InputOwner::Diff if mode == Mode::Normal && diff_tree => "CHANGES",
            InputOwner::Diff if mode == Mode::Normal => "GIT DIFF",
            // Loading a diff keeps the comparison label if it is already shown.
            InputOwner::DiffLoad if diff_tree => "CHANGES",
            InputOwner::DiffLoad if reading_diff => "GIT DIFF",
            _ => mode_label,
        }
        .to_owned()
    };
    let filter_mode = matches!(owner, InputOwner::Picker | InputOwner::PickerOpen)
        .then(|| workspace.picker())
        .flatten()
        .filter(|picker| !picker.is_exploration())
        .map(Picker::filter_mode);
    let label = if let Some(filter) = filter_mode {
        let full = format!("{label} · {filter}");
        if display_width(&full, 0) < usize::from(status_width) {
            full
        } else {
            filter.to_owned()
        }
    } else {
        label
    };
    let mut label = if let Some(name) = input.recording_macro {
        if usize::from(status_width) > display_width(&label, 0) + 10 {
            format!("{label} [rec @{name}]")
        } else {
            format!("@{name} {label}")
        }
    } else {
        label
    };
    if let Some(rejection) = input.insert_rejection {
        use crate::editing::InsertRejection;
        label = match rejection {
            InsertRejection::Comment if status_width >= 37 => "Can't comment here · Esc to resume",
            InsertRejection::Comment if status_width >= 18 => "Esc · No comment",
            InsertRejection::Comment => "Esc",
            InsertRejection::Canceled => "Insert canceled (Esc)",
        }
        .into();
    } else if mode == Mode::Normal && window_modal && owner != InputOwner::Diff {
        if workspace.modal.awaiting_replacement() {
            label.push_str(" · replace");
        } else if workspace.modal.awaiting_surround_delimiter() {
            use std::fmt::Write;
            label.push_str(" · delimiter");
            if let Some(target_line) = surround
                .as_ref()
                .map(|range| workspace.document.line_of(range.start))
                && target_line != workspace.cursor_line()
            {
                let _ = write!(label, " L{}", target_line + 1);
            }
        }
    }
    let mut cursor = None;
    let mut focused_rect = Rect::default();
    let mut reader_rect = None;
    workspace.begin_terminal_layout();
    let separator = Style::default().fg(theme.pane_separator.into());
    let argument = workspace.selected_argument();
    let mut substitution_target = false;
    for (id, pane) in panes {
        let rect = Rect::new(body.x + pane.x, body.y + pane.y, pane.width, pane.height);
        let queue_height = workspace.pi_queue_panel_height(id, rect.height);
        if workspace.is_quickfix_window(id) {
            let pos = paint_quickfix(frame, rect, workspace, theme);
            if quickfix {
                cursor = pos;
                focused_rect = rect;
            }
        } else {
            let document_id = workspace
                .pane_document_id(id)
                .expect("document pane exists");
            let focused = id == active && !quickfix && !queue_focused;
            let strip_rows = workspace.pi_thumbnail_rows(
                id,
                crate::workspace::PaneArea {
                    height: pane.height - queue_height,
                    ..pane
                },
            );
            let text_rect = Rect {
                y: rect.y + strip_rows,
                height: rect.height - strip_rows - queue_height,
                ..rect
            };
            workspace.size_terminal(document_id, pane.width, pane.height, focused);
            let git = workspace.git_pane_changes(document_id);
            let spelling = workspace.spelling_marks(id);
            let diff = workspace.diff_viewer(id);
            let coverage = if workspace.show_coverage_shading() {
                diff.map_or_else(
                    || workspace.coverage_file(id),
                    |viewer| workspace.diff_coverage_file(viewer),
                )
            } else {
                None
            };
            let pos = if rect.is_empty() {
                None
            } else if let Some(viewer) = diff.filter(|viewer| !viewer.editable) {
                git_diff::paint(frame.buffer_mut(), rect, viewer, coverage, focused, theme)
            } else if workspace.is_terminal_buffer(document_id) {
                if focused && shell_input {
                    paint_shell(frame, rect, workspace.terminal_screen(document_id), theme)
                } else {
                    paint_terminal_inspection(
                        frame,
                        rect,
                        workspace,
                        id,
                        document_id,
                        focused,
                        theme,
                    )
                }
            } else {
                let (document, view, viewport) = workspace
                    .pane_document_viewport(id)
                    .expect("layout prepared a document viewport");
                if let Some(target) = pictures.as_deref_mut() {
                    if let Some(graphics) = image_graphics {
                        image_preview::strip(
                            frame,
                            Rect {
                                height: strip_rows,
                                ..rect
                            },
                            document,
                            focused.then_some(view.cursor),
                            graphics,
                            target,
                            theme,
                        );
                    }
                    pictures::collect(target, text_rect, document, viewport);
                }
                let highlights = syntax
                    .as_deref_mut()
                    .map_or_else(syntax::Layers::default, |syntax| {
                        syntax.observe(document_id, document)
                    });
                let history = history.filter(|_| focused);
                let explorer = workspace.is_explorer(document_id);
                let guide = if focused
                    && history.is_none()
                    && !explorer
                    && !diff_tree
                    && report_label.is_none()
                {
                    active_guide.as_mut().map(|(state, now)| {
                        (
                            &mut **state,
                            *now,
                            indent_guides::GuideOwner {
                                pane: id,
                                document: document_id,
                                revision: document.revision(),
                            },
                        )
                    })
                } else {
                    None
                };
                let substitute_hit = focused.then(|| workspace.substitute_hit()).flatten();
                let projection = focused
                    .then(|| workspace.substitution_projection())
                    .flatten();
                substitution_target |= substitute_hit.is_some() || projection.is_some();
                let colors = DocumentStyle {
                    theme,
                    highlights,
                    git: git.as_deref(),
                    coverage,
                    spelling: spelling.as_deref().unwrap_or_default(),
                    occurrences: if focused {
                        workspace.occurrence_highlights()
                    } else {
                        &[]
                    },
                    focused,
                    explorer: explorer.then_some((&*workspace, document_id)),
                    guide,
                    bracket_mode: bracket_mode.filter(|_| focused),
                    argument: if focused { argument.clone() } else { None },
                    yank: if focused { yank.as_ref() } else { None },
                    surround: if focused { surround.as_ref() } else { None },
                    substitution: substitute_hit.map(std::slice::from_ref),
                };
                if let Some((projected, projected_view, ranges)) = projection.as_ref()
                    && let Some(viewport) = projected_view.viewport()
                {
                    let colors = DocumentStyle {
                        highlights: syntax::Layers::default(),
                        spelling: &[],
                        occurrences: &[],
                        coverage: None,
                        guide: None,
                        substitution: Some(ranges),
                        ..colors
                    };
                    if let Some(viewer) = diff {
                        git_diff::paint_working(
                            frame,
                            rect,
                            viewer,
                            projected,
                            projected_view,
                            viewport,
                            colors,
                        )
                    } else {
                        paint_pane(
                            frame,
                            text_rect,
                            projected,
                            projected_view,
                            viewport,
                            None,
                            colors,
                        )
                    }
                } else if let Some(viewer) = diff.filter(|_| history.is_none()) {
                    git_diff::paint_working(frame, rect, viewer, document, view, viewport, colors)
                } else {
                    paint_pane(frame, text_rect, document, view, viewport, history, colors)
                }
            };
            if focused {
                cursor = pos;
                focused_rect = text_rect;
                if focused_reader {
                    let inset = workspace.diff_viewer(id).map_or(0, |viewer| {
                        let tree = viewer.layout(rect.width).0;
                        tree + u16::from(tree != 0)
                    });
                    let comparison = Rect {
                        x: rect.x + inset,
                        width: rect.width.saturating_sub(inset),
                        ..rect
                    };
                    reader_rect = Some(comparison);
                    cursor = git_diff::paint_reader(frame, comparison, workspace, theme);
                }
            }
        }
        if queue_height > 0 {
            let queue = Rect::new(
                rect.x,
                rect.bottom() - queue_height,
                rect.width,
                queue_height,
            );
            let caret = pi_queue::paint(frame, queue, workspace, theme);
            if queue_focused {
                cursor = caret;
                focused_rect = queue;
            }
        }
        if rect.right() < body.right() {
            for y in rect.y..rect.bottom() {
                frame
                    .buffer_mut()
                    .set_stringn(rect.right(), y, "│", 1, separator);
            }
        }
        if rect.bottom() < body.bottom() {
            let width = usize::from(rect.width);
            frame.buffer_mut().set_stringn(
                rect.x,
                rect.bottom(),
                "─".repeat(width),
                width,
                separator,
            );
        }
    }
    if let Some((guide, _)) = active_guide {
        guide.finish_frame();
    }
    if workspace.diff_tree_loading() {
        cursor = None;
    }
    let overlay_area = if body.is_empty() { area } else { body };
    let suggestion_rows = if detached_search {
        workspace
            .detached_text()
            .and_then(|buffer| buffer.prompt_suggestions())
    } else {
        workspace.prompt_suggestions()
    }
    .map_or(u16::from(workspace.reviewing_substitution()), |list| {
        list.rows.len().min(6) as u16
    });
    let search_rect = (search_prompt || substitution_target).then(|| {
        let target = cursor.and_then(|caret| {
            if detached_search || substitution_target {
                Some(Rect::new(focused_rect.x, caret.y, focused_rect.width, 1))
            } else {
                search_hit_row(workspace, focused_rect, caret)
            }
        });
        search_prompt_area(overlay_area, target, suggestion_rows)
    });
    {
        let document = workspace.active_document_id();
        let terminal = workspace.terminal_label(document);
        let pi_context = pi_status::ContextLabel::new(workspace);
        let pi_draft = pi_context.is_some() && workspace.document.is_pi_draft();
        let pi_transcript = pi_context.is_some() && workspace.document.is_pi();
        let capacity = workspace
            .draft_capacity()
            .filter(|&room| room <= 1024)
            .map_or_else(String::new, |room| format!(" · {room} B left"));
        let file_path = if workspace.document.is_nest_draft() {
            format!(
                "Nest {}{capacity} · Ctrl-y queue follow-up · Ctrl-g steer",
                workspace.nest_identity()
            )
        } else if workspace.document.is_nest() && !workspace.nest_identity().is_empty() {
            format!("Nest {}", workspace.nest_identity())
        } else {
            workspace.item_label(document).unwrap_or_else(|| {
                let document = &workspace.document;
                if let Some(url) = document.web_snapshot_url() {
                    let url = &url[..url::Position::AfterPath];
                    let reader = if document.rendered_markdown().is_some() {
                        workspace.reader_label()
                    } else {
                        ""
                    };
                    let mut label = format!("{url}{reader}");
                    if let Some(time) = document.web_fetched_at()
                        && let Ok(elapsed) = time.duration_since(std::time::UNIX_EPOCH)
                    {
                        let seconds = elapsed.as_secs();
                        label.push_str(&format!(
                            " · fetched {:02}:{:02}:{:02} UTC",
                            seconds / 3600 % 24,
                            seconds / 60 % 60,
                            seconds % 60
                        ));
                    }
                    return label;
                }
                if let Some(mut path) = workspace.status_file_path() {
                    if document.rendered_markdown().is_some() {
                        path.push_str(workspace.reader_label());
                    }
                    return path;
                }
                document
                    .rendered_label()
                    .unwrap_or_else(|| "[No Name]".into())
            })
        };
        let pin = workspace
            .pinned_project()
            .map(|root| safe_text(&root.to_string_lossy()));
        let pinned_path = pin
            .as_ref()
            .map(|root| format!("[pin: {root}] {file_path}"));
        let path = pinned_path.as_deref().unwrap_or(&file_path);
        let modified = if workspace.document.is_dirty() {
            " [+]"
        } else {
            ""
        };
        let local_buffer = workspace.detached_text();
        let search_feedback = search_prompt
            .then(|| match local_buffer {
                Some(buffer) => buffer.search_prompt_feedback(),
                None => workspace.search_prompt_feedback(),
            })
            .flatten();
        let row = Rect::new(area.x, body.bottom(), area.width, 1);
        let style = Style::default()
            .fg(theme.status_foreground.into())
            .bg(theme.status_background.into());
        let mut left = row;
        let queue_in_status = workspace.pi_queue_in_status();
        let context_width = pi_context
            .as_ref()
            .map_or(0, |context| context.minimum_width() as u16)
            .saturating_add(if queue_in_status { 2 } else { 0 })
            .min(row.width);
        if let Some(at) = position {
            let width = row.width.saturating_sub(context_width).min(at.len() as u16);
            left.width -= width;
            if width > 0 {
                frame.render_widget(
                    Paragraph::new(&at[at.len() - usize::from(width)..]).style(style),
                    Rect::new(left.right(), row.y, width, 1),
                );
            }
            // Keep a gap even when the status to the left is clipped.
            if left.width > context_width {
                left.width -= 1;
                frame
                    .buffer_mut()
                    .set_style(Rect::new(left.right(), row.y, 1, 1), style);
            }
        }
        let pending_keys = showcmd::suffix(
            &pending_keys,
            usize::from(left.width.saturating_sub(context_width)),
        );
        if !pending_keys.is_empty() {
            let width = display_width(pending_keys, 0) as u16;
            left.width -= width;
            frame.render_widget(
                Paragraph::new(pending_keys).style(style),
                Rect::new(left.right(), row.y, width, 1),
            );
            if left.width > context_width {
                left.width -= 1;
                frame
                    .buffer_mut()
                    .set_style(Rect::new(left.right(), row.y, 1, 1), style);
            }
        }
        let mut path_status = false;
        let status = if workspace.comparison_pending() {
            "Comparing with disk… Esc cancels".into()
        } else if workspace.picker_opening() || workspace.command_opening() {
            "Esc: cancel open".into()
        } else if workspace.diff_tree_loading() {
            "Esc: cancel diff load".into()
        } else if tree_search && !workspace.diff_tree_visible() {
            "Resize or Ctrl-c".into()
        } else if owner == InputOwner::Prompt
            && let Some(feedback) = workspace.substitution_feedback()
        {
            feedback
        } else if owner == InputOwner::DirectSearch
            && let Some(feedback) = local_buffer.map_or_else(
                || workspace.direct_search_feedback(),
                |buffer| buffer.direct_search_feedback(),
            )
        {
            feedback.into()
        } else if owner == InputOwner::Prompt
            && local_buffer.map_or_else(
                || workspace.search_submission_pending(),
                |buffer| buffer.search_submission_pending(),
            )
        {
            "Esc: cancel search".into()
        } else if let Some(feedback) = search_feedback {
            let prefix = if tree_search {
                "Tree search"
            } else {
                workspace.search_mode_label().unwrap_or("Search")
            };
            let short = feedback
                .strip_prefix("Invalid pattern at byte ")
                .and_then(|detail| detail.split_once(':'))
                .map(|(offset, _)| format!("{prefix}: error @{offset}"));
            let full = format!("{prefix}: {feedback}");
            if display_width(&full, 0) > usize::from(left.width) {
                short.unwrap_or(full)
            } else {
                full
            }
        } else if search_prompt && search_rect.is_some_and(|rect| rect.height < 3 || rect.width < 8)
        {
            let mode = mode_label;
            format!(
                "{} {mode}",
                if tree_search {
                    "Tree search"
                } else {
                    workspace.search_mode_label().unwrap_or("Search")
                }
            )
        } else if terminal.is_some()
            && let Some(status) = workspace
                .terminal_screen(document)
                .and_then(|screen| screen.status.as_deref())
        {
            let fixed = display_width(&format!(" {label}    {status}"), 0);
            let budget = usize::from(left.width).saturating_sub(fixed);
            if budget == 0 {
                format!(" {label}  {status}")
            } else {
                let name = buffer_row::identity_suffix(&safe_text(path), budget);
                format!(" {label}  {name}  {status}")
            }
        } else if diff_tree && !workspace.diff_tree_visible() {
            "Ctrl-l: comparison · tree hidden".into()
        } else if diff_tree && !tree_search {
            let pin = if pin.is_some() { "[pin]  " } else { "" };
            let prefix = format!(" {label}  {pin}Space E Explorer · ");
            let path = workspace.diff_tree_selected_path().map(|path| {
                let width = usize::from(left.width).saturating_sub(display_width(&prefix, 0));
                buffer_row::identity_suffix(&safe_text(&path.to_string_lossy()), width)
            });
            format!("{prefix}{}", path.as_deref().unwrap_or_default())
        } else if workspace.is_explorer(document) && !quickfix {
            let switch = if workspace.tab_diff_pane().is_some() {
                "Space e Changes · "
            } else {
                ""
            };
            let plan = if workspace.document.is_dirty() {
                "Plan · :w review · u undo · "
            } else {
                ""
            };
            format!(" {label}  {switch}{plan}{path}{modified}")
        } else if quickfix {
            format!(" {label}  [Quickfix List] [-]")
        } else if shell_input {
            format!(" {label}  {path}")
        } else if owner == InputOwner::PiQuestion {
            format!(" {label}  Pi reply")
        } else if owner == InputOwner::PiAnnotation {
            format!(" {label}  Source annotation")
        } else if queue_focused && !search_prompt {
            format!(" {label}  Pi queue")
        } else {
            path_status = true;
            let modified = if reading_diff { "" } else { modified };
            format!(" {label}  {path}{modified}")
        };
        let search = (!shell_input)
            .then(|| {
                let (document, view) = local_buffer
                    .map_or((&workspace.document, &workspace.view), |buffer| {
                        (&buffer.document, &buffer.view)
                    });
                view.search_position(document.revision())
            })
            .flatten()
            .map(|(hit, total)| match hit {
                Some(hit) => format!("  {hit}/{total} "),
                None => format!("  –/{total} "),
            });
        // Search feedback may use spare room before the coordinates, never after them.
        if let Some(search) = search {
            let width = display_width(&search, 0) as u16;
            let minimum = if path_status && !reading_diff || quickfix && !search_prompt {
                display_width(&label, 0) + 2
            } else {
                display_width(&status, 0)
            };
            if usize::from(left.width.saturating_sub(context_width)) >= usize::from(width) + minimum
            {
                left.width -= width;
                frame.render_widget(
                    Paragraph::new(search).style(style),
                    Rect::new(left.right(), row.y, width, 1),
                );
            }
        }
        let mut status = safe_text(&status);
        let pi_surface = path_status && (pi_draft || pi_transcript);
        if path_status && !pi_surface {
            let width = usize::from(left.width.saturating_sub(context_width));
            let modified = if reading_diff { "" } else { modified };
            let occupied = display_width(&status, 0);
            let nest = !workspace.nest_identity().is_empty()
                && (workspace.document.is_nest() || workspace.document.is_nest_draft());
            let fixed = display_width(&format!(" {label}  {modified}"), 0);
            let coverage = if reading_diff && workspace.coverage_menu_open() {
                None
            } else {
                // Prefer the full path over optional counts. If only a percentage
                // fits, allow path clipping but leave room for its ending and [+].
                let name = file_path.rsplit('/').next().unwrap_or(&file_path);
                let minimum = if nest {
                    occupied
                } else {
                    fixed + display_width(name, 0).min(8)
                };
                coverage::status(workspace, width, occupied, minimum)
            };
            let path_width = width.saturating_sub(
                coverage
                    .as_ref()
                    .map_or(0, |label| 2 + display_width(label, 0)),
            );
            if occupied > path_width && nest {
                let id = workspace
                    .nest_identity()
                    .split_whitespace()
                    .next()
                    .unwrap_or_default();
                status = format!(" {id} {label}{capacity}");
            } else if occupied > path_width {
                status = if path_width <= fixed {
                    format!(" {label}{modified}")
                } else {
                    let path = clipped_status_path(&file_path, pin.as_deref(), path_width - fixed);
                    format!(" {label}  {path}{modified}")
                };
            }
            let mut occupied = display_width(&status, 0);
            if let Some(coverage) = coverage {
                status.push_str("  ");
                status.push_str(&coverage);
                occupied += 2 + display_width(&coverage, 0);
            }
            let budget = width.saturating_sub(occupied + 2);
            if budget >= 3
                && bracket_mode.is_some()
                && !quickfix
                && !diff_tree
                && terminal.is_none()
                && let Some(crumbs) = breadcrumbs_for_status(workspace, syntax.as_deref(), budget)
            {
                status.push_str("  ");
                status.push_str(&crumbs);
            }
        } else if reading_diff && !workspace.coverage_menu_open() {
            let occupied = display_width(&status, 0);
            if let Some(coverage) =
                coverage::status(workspace, usize::from(left.width), occupied, occupied)
            {
                status.push_str("  ");
                status.push_str(&coverage);
            }
        }
        let queue_indicator = queue_in_status.then(|| {
            let count = workspace.pi_queue_count();
            let text = if left.width < 18 {
                format!("Q{count} ")
            } else {
                format!("Queue {count} · ")
            };
            Span::styled(
                text,
                Style::default().fg(theme.overlay_border.into()).bold(),
            )
        });
        let width =
            usize::from(left.width).saturating_sub(queue_indicator.as_ref().map_or(0, Span::width));
        let mut spans = if let Some(context) = pi_context {
            if pi_surface {
                pi_status::pi_status_label(
                    workspace, &context, width, &label, modified, pi_draft, theme,
                )
            } else {
                context.append_to_status(workspace, status, width, theme)
            }
        } else {
            vec![Span::raw(status)]
        };
        if let Some(indicator) = queue_indicator {
            spans.insert(0, indicator);
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(style), left);
    }
    const STARTUP_HINT: &str = "sk  Find a shortcut";
    if body.height >= 4
        && usize::from(body.width) >= STARTUP_HINT.len() + 6
        && workspace.show_startup_hint()
    {
        let x = body.x + (body.width - STARTUP_HINT.len() as u16) / 2;
        frame.buffer_mut().set_string(
            x,
            body.y + body.height / 2,
            STARTUP_HINT,
            Style::default().fg(theme.overlay_muted.into()),
        );
    }
    let mut protected = None;
    let mut command_prompt = None;
    let mut editing_caret = cursor;
    if owner == InputOwner::GitStage
        && let Some((rows, offset)) = workspace.git_stage_review()
    {
        let decision = workspace.confirmation();
        let (rect, visible) = git_diff::stage_review(
            frame,
            overlay_area,
            theme,
            rows,
            offset,
            workspace.confirmation_warming_up(),
        );
        workspace.report_confirmation_drawn(decision.filter(|_| visible));
        protected = Some(rect);
        editing_caret = None;
    } else if owner == InputOwner::ExplorerReview
        && let Some((changes, offset)) = workspace.explorer_review()
    {
        let decision = workspace.confirmation();
        let width = overlay_area.width.min(96);
        let height = overlay_area.height.min(22).min(
            u16::try_from(
                changes
                    .iter()
                    .map(|label| {
                        display_width(label, 0)
                            .div_ceil(usize::from(width.saturating_sub(2).max(1)))
                    })
                    .sum::<usize>()
                    + 4,
            )
            .unwrap_or(u16::MAX),
        );
        let rect = Rect::new(
            overlay_area.x + (overlay_area.width - width) / 2,
            overlay_area.y + (overlay_area.height - height) / 4,
            width,
            height,
        );
        clear_overlay(frame, rect, theme);
        let fits =
            width >= 26 && overlay_area.height >= 6 && height >= 4 && changes.get(offset).is_some();
        let warming_up = workspace.confirmation_warming_up();
        let (title, actions) = if !fits {
            (" Resize or Esc ".into(), "Resize or Esc")
        } else {
            let actions = if warming_up {
                "Esc Cancel"
            } else if width >= 55 {
                "Enter Apply · Esc Cancel · j/k Scroll · g Go to row"
            } else {
                "Enter Apply · Esc Cancel"
            };
            let mut title = format!(" Apply {} filesystem changes ", changes.len());
            if display_width(&title, 0) > usize::from(width.saturating_sub(2)) {
                title = format!(" Apply {} changes ", changes.len());
            }
            (title, actions)
        };
        let rows = std::iter::once(Line::from(actions))
            .chain(
                changes
                    .iter()
                    .skip(offset)
                    .filter(|_| fits)
                    .map(|row| Line::from(safe_text(row))),
            )
            .take(usize::from(height))
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(rows)
                .wrap(ratatui::widgets::Wrap { trim: false })
                .block(
                    Block::bordered()
                        .border_style(Style::default().fg(theme.overlay_border.into()))
                        .title(title),
                ),
            rect,
        );
        workspace.report_confirmation_drawn(decision.filter(|_| fits && !warming_up));
        protected = Some(rect);
        editing_caret = None;
    } else if owner == InputOwner::PiQuestion {
        let (rect, caret) = pi::paint_question(frame, overlay_area, workspace, theme);
        protected = rect;
        editing_caret = caret;
    } else if owner == InputOwner::PiAnnotation {
        let (rect, caret) = pi::paint_annotation(frame, overlay_area, workspace, theme);
        protected = rect;
        editing_caret = caret;
    } else if owner == InputOwner::AgentChoice
        && let Some(rows) = workspace.agent_choice_rows()
    {
        let decision = workspace.confirmation();
        let width = overlay_area.width.min(42);
        let height = overlay_area.height.min(rows.len() as u16 + 2);
        let rect = Rect::new(
            overlay_area.x + (overlay_area.width - width) / 2,
            overlay_area.y + (overlay_area.height - height) / 4,
            width,
            height,
        );
        let warming_up = workspace.confirmation_warming_up();
        let visible = !warming_up
            && height >= rows.len() as u16 + 2
            && rows.iter().all(|row| row.len() + 2 <= usize::from(width));
        let rows = if visible {
            rows
        } else if warming_up {
            vec!["Esc Cancel"]
        } else {
            vec!["Esc Cancel · Resize"]
        };
        clear_overlay(frame, rect, theme);
        frame.render_widget(
            Paragraph::new(rows.into_iter().map(Line::from).collect::<Vec<_>>()).block(
                Block::bordered().border_style(Style::default().fg(theme.overlay_border.into())),
            ),
            rect,
        );
        workspace.report_confirmation_drawn(decision.filter(|_| visible));
        protected = Some(rect);
        editing_caret = None;
    } else if let Some(review) = workspace.disk_comparison() {
        let width = overlay_area.width.min(136);
        let info = format!(
            "Change {}/{} · {}",
            review.selected + 1,
            review.total,
            review.decision
        );
        let footer = if width >= 65 {
            vec![
                Line::from(format!("{info} · [ ] select · hjkl scroll")),
                Line::from("m Keep mine · t Take disk · Enter Apply · Esc Cancel"),
            ]
        } else if width >= 39 {
            vec![
                Line::from(info),
                Line::from("m Keep mine · t Take disk · [ ] select"),
                Line::from("Enter Apply · Esc Cancel · hjkl scroll"),
            ]
        } else {
            vec![
                Line::from(info),
                Line::from("m Mine · t Disk · [ ]"),
                Line::from("Enter Apply · Esc Cancel"),
            ]
        };
        let footer_height = footer.len() as u16;
        if width < 24 || overlay_area.height < footer_height + 3 {
            let rect = Rect {
                width,
                height: 1,
                ..overlay_area
            };
            clear_overlay(frame, rect, theme);
            frame.render_widget(Paragraph::new("Esc Cancel · Resize"), rect);
            protected = Some(rect);
        } else {
            let height = (review.change.rows.min(usize::from(u16::MAX)) as u16)
                .saturating_add(2)
                .min(overlay_area.height - footer_height);
            let area = Rect::new(
                overlay_area.x + (overlay_area.width - width) / 2,
                overlay_area.y + (overlay_area.height - height - footer_height) / 3,
                width,
                height + footer_height,
            );
            clear_overlay(frame, area, theme);
            let half = width / 2;
            for (x, width, label, start, content) in [
                (
                    area.x,
                    half,
                    "Mine",
                    review.change.line,
                    &review.change.mine,
                ),
                (
                    area.x + half,
                    width - half,
                    "Disk",
                    review.change.disk_line,
                    &review.change.theirs,
                ),
            ] {
                let mut rows: Vec<_> = content
                    .split_inclusive('\n')
                    .skip(review.scroll)
                    .take(usize::from(height - 2))
                    .map(|line| disk_comparison_line(line, review.column, usize::from(width - 2)))
                    .collect();
                if content.is_empty() {
                    rows.push(Line::from("∅"));
                }
                frame.render_widget(
                    Paragraph::new(rows).block(
                        Block::bordered()
                            .border_style(Style::default().fg(theme.overlay_border.into()))
                            .title(format!(" {label} · line {} ", start + review.scroll)),
                    ),
                    Rect::new(x, area.y, width, height),
                );
            }
            frame.render_widget(
                Paragraph::new(footer),
                Rect::new(area.x, area.y + height, width, footer_height),
            );
            protected = Some(area);
        }
        editing_caret = None;
    } else if owner == InputOwner::Close {
        let decision = workspace.confirmation();
        let pending = workspace.close_rows();
        let tab_close = workspace.tab_close_prompt();
        let title = if workspace.reviewing_quit() {
            "Unsaved changes:"
        } else if tab_close.is_some() {
            "Close tab:"
        } else {
            "Close buffer:"
        };
        let width = overlay_area
            .width
            .min(if tab_close.is_some() { 80 } else { 56 });
        let bordered =
            width >= 34 && overlay_area.height >= if tab_close.is_some() { 5 } else { 4 };
        let list = !pending.is_empty() && width >= 24 && overlay_area.height >= 3;
        let height = overlay_area.height.min(if list {
            2 + u16::from(bordered) * 2 + pending.len().min(16) as u16
        } else if bordered {
            4
        } else {
            3
        });
        let rect = Rect::new(
            overlay_area.x + (overlay_area.width - width) / 2,
            overlay_area.y + (overlay_area.height - height) / 4,
            width,
            height,
        );
        clear_overlay(frame, rect, theme);
        let mut content = rect;
        if bordered {
            let border = Style::default().fg(theme.overlay_border.into());
            let block = Block::bordered()
                .border_style(border)
                .title(format!(" {title} "));
            content = block.inner(rect);
            frame.render_widget(block, rect);
        }
        let saving = tab_close.is_some_and(|(_, saving)| saving);
        let warming_up = workspace.confirmation_warming_up();
        let mut choices_visible = !warming_up
            && !saving
            && if tab_close.is_some() {
                list
            } else {
                bordered || content.height >= 3 && content.width >= 19
            };
        let mut rows = Vec::new();
        if let Some((id, _)) = tab_close {
            let selected = pending.iter().position(|row| row.id == id);
            choices_visible &= selected.is_some();
            let selected = selected.unwrap_or_default();
            let count = if list {
                usize::from(content.height - 2)
            } else {
                usize::from(content.height >= 2)
            };
            let start = selected
                .saturating_sub(count / 2)
                .min(pending.len().saturating_sub(count));
            for entry in pending.iter().skip(start).take(count) {
                let tag = format!("Tab {} · ", entry.tabs);
                let budget = usize::from(content.width).saturating_sub(display_width(&tag, 0));
                let label = if entry.scratch {
                    // The beginning of the first line identifies a scratch buffer.
                    safe_text(&entry.name)
                } else if entry.name.starts_with('/') {
                    buffer_row::identity_suffix(&safe_text(&entry.name), budget)
                } else {
                    history_label(&entry.name, budget)
                };
                let mut row = Line::from(format!("{tag}{label}"));
                if entry.id == id {
                    choices_visible &= budget > 0 && !label.is_empty();
                    row = row.style(Style::default().bg(theme.picker_selection.into()).bold());
                }
                rows.push(row);
            }
            if choices_visible {
                let navigation = format!(
                    "j/k {}/{} · Enter Visit · a Save all",
                    selected + 1,
                    pending.len()
                );
                rows.push(Line::from(
                    if display_width(&navigation, 0) <= usize::from(content.width) {
                        navigation
                    } else {
                        "j/k Enter Visit · a All".into()
                    },
                ));
            }
        } else if content.height >= 2 {
            if let Some((id, name)) = workspace.buffer_close_target() {
                let tag = format!("Buffer #{id} ");
                let name = buffer_row::identity_suffix(
                    &safe_text(&name),
                    usize::from(content.width).saturating_sub(tag.len()),
                );
                choices_visible &= !name.is_empty();
                rows.push(Line::from(format!("{tag}{name}")));
            } else {
                choices_visible = false;
            }
        }
        if choices_visible {
            if content.width >= 31 {
                rows.push(Line::from("Esc Cancel · s Save · d Discard"));
            } else if list {
                rows.push(Line::from("Esc · s Save · d Drop"));
            } else {
                rows.push(Line::from("Esc Cancel"));
                rows.push(Line::from("s Save · d Discard"));
            }
        } else {
            rows.push(Line::from(if saving {
                "Esc Cancel · Saving…"
            } else if !warming_up && content.width >= 20 {
                "Esc Cancel · Resize"
            } else {
                "Esc Cancel"
            }));
        }
        frame.render_widget(Paragraph::new(rows), content);
        workspace.report_confirmation_drawn(decision.filter(|_| choices_visible));
        protected = Some(rect);
        editing_caret = None;
    } else if workspace.choosing_quick_fix() {
        protected = picker::paint_actions(frame, overlay_area, workspace, theme);
        editing_caret = None;
    } else if workspace.reviewing_refactor() {
        protected = paint_refactor(frame, refactor_area(overlay_area), workspace, theme);
        editing_caret = None;
    } else if let Some((_, rows, offset)) = workspace.active_report() {
        clear_overlay(frame, body, theme);
        let height = usize::from(body.height);
        let lines: Vec<_> = rows
            .iter()
            .skip(offset.min(rows.len().saturating_sub(height)))
            .take(height)
            .map(|row| Line::from(row.as_str()))
            .collect();
        frame.render_widget(Paragraph::new(lines), body);
        editing_caret = None;
    } else if matches!(
        owner,
        InputOwner::ExplorationDialog | InputOwner::Picker | InputOwner::PickerOpen
    ) && let Some(rect) = coverage::paint(frame, body, workspace, theme)
    {
        protected = Some(rect);
        editing_caret = None;
    } else if matches!(owner, InputOwner::Picker | InputOwner::PickerOpen)
        && let Some(picker) = workspace.picker_mut()
    {
        protected = Some(picker::paint(frame, overlay_area, picker, theme));
        editing_caret = None;
    } else if matches!(owner, InputOwner::Prompt | InputOwner::Refactor)
        && let Some(prompt) = workspace.prompt()
    {
        let local_buffer = workspace.detached_text().filter(|_| detached);
        let (suggestions, mode) = if let Some(buffer) = local_buffer {
            (buffer.prompt_suggestions(), buffer.search_mode_label())
        } else {
            (
                workspace.prompt_suggestions(),
                workspace.search_mode_label(),
            )
        };
        let rect =
            search_rect.unwrap_or_else(|| command_prompt_area(overlay_area, suggestion_rows));
        protected = Some(rect);
        command_prompt = (prompt.prefix == ':').then_some(rect);
        let badge = mode.map(|mode| {
            let case = match local_buffer {
                Some(buffer) => buffer.search_case_label(rect.width < 40),
                None => workspace.search_case_label(rect.width < 40),
            };
            match case {
                Some(case) if rect.width >= 49 => format!("{mode} · {case} · Ctrl-y"),
                Some(case) if rect.width >= 23 => format!("{mode} · {case}"),
                _ => mode.to_owned(),
            }
        });
        paint_command_prompt(
            frame,
            rect,
            prompt,
            badge
                .as_deref()
                .map(|mode| (if tree_search { "Tree search" } else { "Search" }, mode)),
            suggestions,
            local_buffer.is_none() && workspace.choosing_save_path(),
            theme,
        );
        if rect.height >= 4
            && let Some(preview) = workspace.substitute_review_detail()
        {
            frame.buffer_mut().set_stringn(
                rect.x + 1,
                rect.y + 2,
                safe_text(&preview),
                usize::from(rect.width.saturating_sub(2)),
                Style::default().fg(theme.picker_accent.into()),
            );
        }
        if detached {
            if let Some(buffer) = workspace.detached_text_mut() {
                buffer.set_prompt_suggestion_visibility(rect.height > 3);
            }
        } else {
            workspace.set_prompt_suggestion_visibility(rect.height > 3);
        }
        if workspace.reviewing_substitution()
            && let Some(cursor) = cursor
        {
            frame.set_cursor_position(cursor);
        }
        editing_caret = None;
    } else if owner == InputOwner::PiImagePreview {
        if let Some(image) = workspace.pi_image_preview() {
            protected = image_preview::enlarged(
                frame,
                overlay_area,
                image,
                image_graphics,
                pictures.as_deref_mut(),
                theme,
            );
        }
        editing_caret = None;
    } else if shell_input || quickfix || queue_focused || focused_reader {
        protected = reader_rect;
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
    } else if workspace
        .preview()
        .is_some_and(|preview| matches!(&preview.content, PreviewContent::ComparisonHunk { .. }))
    {
        if let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
        let tree = workspace
            .diff_viewer(workspace.active_pane())
            .map_or(0, |viewer| viewer.layout(focused_rect.width).0);
        let inset = tree + u16::from(tree != 0);
        let comparison = Rect {
            x: focused_rect.x + inset,
            width: focused_rect.width.saturating_sub(inset),
            ..focused_rect
        };
        let preview = workspace.preview().expect("comparison preview is visible");
        if let PreviewContent::ComparisonHunk { index, total, hunk } = &preview.content {
            protected = preview::paint_comparison_hunk(
                frame,
                comparison,
                cursor,
                (*index, *total, hunk),
                theme,
            );
        }
    } else if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
        protected = if let Some(menu) = workspace.spell_menu() {
            spell::paint(frame, focused_rect, cursor, menu, theme)
        } else if let Some(view) = workspace.completion_view() {
            let painted = completion::paint(frame, focused_rect, body, cursor, view, theme);
            if let Some((_, Some(offset))) = painted {
                workspace.clamp_completion_docs(offset);
            }
            painted.map(|(rect, _)| rect)
        } else if let Some(action) = workspace.call_tab_action() {
            completion::paint_signature(
                frame,
                focused_rect,
                cursor,
                workspace.call_signature(),
                action.hint(),
                theme,
            )
        } else if workspace.preview().is_some() {
            let preview = workspace.preview.as_mut().unwrap();
            match &preview.content {
                PreviewContent::Git { title, lines } => preview::paint_git(
                    frame,
                    focused_rect,
                    cursor,
                    title,
                    lines,
                    &mut preview.cursor,
                    theme,
                ),
                PreviewContent::BlameFile(table) => preview::paint_file_blame(
                    frame,
                    focused_rect,
                    table,
                    &mut preview.cursor,
                    theme,
                ),
                PreviewContent::FullBlame(blame) => completion::paint_read_only_help(
                    frame,
                    focused_rect,
                    cursor,
                    ("Full Git blame · ~ parent", &blame.text),
                    &mut preview.cursor,
                    theme,
                ),
                PreviewContent::Symbol(text)
                | PreviewContent::LinkDestination(text)
                | PreviewContent::Blame(text) => {
                    let title = match preview.content {
                        PreviewContent::Blame(_) => "Git blame",
                        PreviewContent::LinkDestination(_) => "Link destination",
                        _ => "Symbol help",
                    };
                    completion::paint_read_only_help(
                        frame,
                        focused_rect,
                        cursor,
                        (title, text),
                        &mut preview.cursor,
                        theme,
                    )
                }
                PreviewContent::Diagnostics => {
                    diagnostics::paint(frame, body, cursor, workspace, theme)
                }
                PreviewContent::ComparisonHunk { .. } => None, // Drawn above, even with no working caret.
            }
        } else {
            None
        };
    }
    // Reports own the full body, including the newest message in row one.
    if report_label.is_some() {
        if let Some(placements) = pictures {
            placements.clear();
        }
        return;
    }
    if owner != InputOwner::PiImagePreview
        && let (Some(placements), Some(overlay)) = (pictures.as_deref_mut(), protected)
    {
        pictures::hide_under(placements, overlay);
    }
    let mut progress = progress.and_then(|(work, now)| {
        progress::Toast::layout(work, now, body, editing_caret, protected, theme)
    });
    if let Some((text, kind)) = toast
        && !((search_prompt
            || workspace.substitution_feedback().is_some()
            || workspace.direct_search_feedback().is_some()
            || workspace.picker_opening()
            || workspace.command_opening())
            && kind == toast::Kind::Feedback)
        && (kind == toast::Kind::Feedback
            || matches!(kind, toast::Kind::PiQuestion { .. }) && report_label.is_none()
            || (protected.is_none() && history.is_none() && report_label.is_none()))
    {
        let text = safe_text(text);
        let beside_progress = [protected, progress.as_ref().map(|toast| toast.rect)];
        let pictures = pictures.as_deref().map_or(&[][..], Vec::as_slice);
        let rect =
            toast::area(body, editing_caret, beside_progress, &text, pictures).or_else(|| {
                // A command result (including errors) wins when two boxes cannot coexist.
                if kind == toast::Kind::Feedback {
                    let rect = toast::area(body, editing_caret, [protected, None], &text, pictures)
                        .or_else(|| {
                            let y = command_prompt?.bottom().min(body.bottom());
                            let below = Rect::new(body.x, y, body.width, body.bottom() - y);
                            toast::area(below, editing_caret, [None, None], &text, pictures)
                        })?;
                    progress = None;
                    Some(rect)
                } else {
                    None
                }
            });
        if let Some(rect) = rect {
            toast::paint(frame, rect, &text, theme);
        } else if kind == toast::Kind::Feedback && !body.is_empty() {
            let status = Rect::new(area.x, body.bottom(), area.width, 1);
            let style = Style::default()
                .fg(theme.status_foreground.into())
                .bg(theme.status_background.into());
            let status_text = if usize::from(status.width)
                >= display_width(&label, 0) + display_width(&text, 0) + 3
            {
                format!(" {label}  {text}")
            } else {
                text
            };
            frame.render_widget(Clear, status);
            frame.render_widget(Paragraph::new(status_text).style(style), status);
        }
    }
    if toast.is_none() && protected.is_none() {
        let rows = workspace.prefix_suggestions(Instant::now());
        if !rows.is_empty() {
            let text = rows.join("\n");
            let pictures = pictures.as_deref().map_or(&[][..], Vec::as_slice);
            if let Some(rect) = toast::area(
                body,
                editing_caret,
                [progress.as_ref().map(|toast| toast.rect), None],
                &text,
                pictures,
            ) {
                toast::paint(frame, rect, &text, theme);
            }
        }
    }
    if let Some(progress) = progress {
        if let Some(placements) = pictures {
            pictures::hide_under(placements, progress.rect);
        }
        progress.paint(frame, theme);
    }
}

fn paint_refactor(
    frame: &mut Frame,
    mut rect: Rect,
    workspace: &mut Workspace,
    theme: &Theme,
) -> Option<Rect> {
    if rect.width < 3 || rect.height < 3 {
        return None;
    }
    let applied_rename = workspace.reviewing_rename_files();
    let stride = if rect.height >= 5 && !applied_rename {
        3
    } else {
        1
    };
    let review = workspace.refactor_review(usize::from((rect.height - 2) / stride))?;
    let height = (review.rows.len().max(1) as u16 * stride + 2).min(rect.height);
    rect.y += (rect.height - height) / 2;
    rect.height = height;
    clear_overlay(frame, rect, theme);
    let footer = if applied_rename && usize::from(rect.width - 2) < display_width(review.footer, 0)
    {
        "s Save · u Undo · ↵ Visit · Esc"
    } else {
        review.footer
    };
    let block = Block::bordered()
        .title(review.title)
        .title_bottom(footer)
        .border_style(Style::default().fg(theme.overlay_border.into()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    for (i, row) in review.rows.iter().enumerate() {
        let y = inner.y + i as u16 * stride;
        let selected = i == review.selected;
        let style = Style::default().fg(theme.overlay_foreground.into());
        let label = if selected {
            style
                .bg(theme.picker_selection.into())
                .add_modifier(Modifier::BOLD)
        } else {
            style
        };
        let buffer = frame.buffer_mut();
        buffer.set_style(Rect::new(inner.x, y, inner.width, 1), label);
        buffer.set_stringn(
            inner.x,
            y,
            safe_text(&row.label),
            usize::from(inner.width),
            label,
        );
        if stride == 3 {
            for (at, marker, text, color) in [
                (y + 1, '-', &row.before, theme.git.deleted),
                (y + 2, '+', &row.after, theme.git.added),
            ] {
                if let Some(text) = text {
                    buffer.set_stringn(
                        inner.x,
                        at,
                        format!("{marker} {}", safe_text(text)),
                        usize::from(inner.width),
                        style.fg(color.into()),
                    );
                }
            }
        }
    }
    Some(rect)
}

fn paint_shell(
    frame: &mut Frame,
    rect: Rect,
    screen: Option<&crate::workspace::ShellScreen>,
    theme: &Theme,
) -> Option<Position> {
    let buffer = frame.buffer_mut();
    let status_style = Style::default().fg(theme.overlay_muted.into());
    let Some(screen) = screen else {
        buffer.set_stringn(
            rect.x,
            rect.y,
            "Starting shell…",
            usize::from(rect.width),
            status_style,
        );
        return None;
    };
    paint_shell_cells(buffer, rect, &screen.rows, theme, 0, |_, _, _, style| style);
    if let Some(status) = &screen.status {
        if screen.rows.is_empty() {
            buffer.set_stringn(
                rect.x,
                rect.y,
                safe_text(status),
                usize::from(rect.width),
                status_style,
            );
        }
        None
    } else {
        screen
            .cursor
            .filter(|&(x, y)| x < rect.width && y < rect.height)
            .map(|(x, y)| Position::new(rect.x + x, rect.y + y))
    }
}

fn paint_shell_cells(
    buffer: &mut Buffer,
    rect: Rect,
    rows: &[Vec<crate::workspace::ShellCell>],
    theme: &Theme,
    left: usize,
    mut overlay: impl FnMut(usize, usize, usize, Style) -> Style,
) {
    for (row_index, (y, row)) in (rect.y..rect.bottom()).zip(rows).enumerate() {
        let mut skip = 0;
        for (dx, (x, cell)) in (rect.x..rect.right())
            .zip(row.iter().skip(left))
            .enumerate()
        {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let color = |[r, g, b]: [u8; 3]| ratatui::style::Color::Rgb(r, g, b);
            let mut style = Style::default()
                .fg(cell.fg.map_or_else(|| theme.foreground.into(), color))
                .bg(cell.bg.map_or_else(|| theme.background.into(), color));
            for (yes, modifier) in [
                (cell.bold, Modifier::BOLD),
                (cell.italic, Modifier::ITALIC),
                (cell.underline, Modifier::UNDERLINED),
                (cell.inverse, Modifier::REVERSED),
                (cell.dim, Modifier::DIM),
            ] {
                if yes {
                    style = style.add_modifier(modifier);
                }
            }
            let width = u16::from(cell.width).min(rect.right() - x);
            let text = if cell.text.is_empty() || width < u16::from(cell.width) {
                " "
            } else {
                &cell.text
            };
            let style = overlay(row_index, left + dx, usize::from(width), style);
            buffer.set_style(Rect::new(x, y, width, 1), style);
            buffer.set_stringn(x, y, safe_text(text), usize::from(width), style);
            skip = width.saturating_sub(1);
        }
    }
}

fn paint_terminal_inspection(
    frame: &mut Frame,
    rect: Rect,
    workspace: &mut Workspace,
    pane: crate::workspace::PaneId,
    id: crate::workspace::DocumentId,
    focused: bool,
    theme: &Theme,
) -> Option<Position> {
    if rect.is_empty() {
        return None;
    }
    let yank = workspace.yank_shape(pane).cloned();
    let (document, view) = workspace.pane_content(pane)?;
    let height = usize::from(rect.height);
    let line = document.line_of(view.cursor);
    // Unlike document scrolloff, inspection must not move the viewport just
    // because the program's cursor was near one of its edges.
    if line < view.top_line {
        view.top_line = line;
    } else if line >= view.top_line.saturating_add(height) {
        view.top_line = line + 1 - height;
    }
    let top = view.top_line;
    let column = view.cursor_column(document);
    let width = usize::from(rect.width);
    view.left_column = view
        .left_column
        .clamp((column + 1).saturating_sub(width), column);
    let left = view.left_column;
    let cursor = focused.then(|| {
        Position::new(
            rect.x + (column - left) as u16,
            rect.y + (line - top) as u16,
        )
    });
    let overlay = TerminalMarks::new(document, view, height, left + width, yank.as_ref());
    let viewport = workspace.request_terminal_viewport(id, top);
    if let Some((screen, skip)) =
        viewport.and_then(|(at, skip)| Some((workspace.terminal_viewport(id, at)?, skip)))
    {
        paint_shell_cells(
            frame.buffer_mut(),
            rect,
            screen.rows.get(skip..).unwrap_or_default(),
            theme,
            left,
            |row, col, width, style| overlay.paint(theme, row, col, width, style),
        );
        cursor
    } else {
        // Viewport requests are fulfilled off-thread. Never flash the plain
        // document renderer or draw selections over unrelated terminal cells.
        let fallback = viewport.and_then(|(at, _)| workspace.nearest_terminal_viewport(id, at));
        paint_shell(
            frame,
            rect,
            fallback.or_else(|| workspace.terminal_screen(id)),
            theme,
        );
        None
    }
}

#[derive(Default)]
struct TerminalMarks {
    rows: Vec<Vec<TerminalMark>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum TerminalMark {
    #[default]
    None,
    Search,
    Yank,
    Selection,
}

impl TerminalMarks {
    fn new(
        document: &Document,
        view: &DocumentView,
        height: usize,
        right: usize,
        yank: Option<&crate::workspace::YankShape>,
    ) -> Self {
        let hits = view.search_highlights(document.revision());
        if view.selection.is_none() && hits.is_empty() && yank.is_none() {
            return Self::default();
        }
        let block = view.visual_block(document);
        let selection = view
            .selection
            .filter(|_| block.is_none())
            .map(|s| s.range(document, view.cursor));
        let mut rows = Vec::with_capacity(height);
        for line in view.top_line..(view.top_line + height).min(document.line_count()) {
            let mut marks = vec![TerminalMark::None; right];
            let block_row = block.as_ref().filter(|block| block.lines.contains(&line));
            if let Some(block) = block_row
                && !block.to_eol
            {
                marks[block.columns.start.min(right)..block.columns.end.min(right)]
                    .fill(TerminalMark::Selection);
            }
            let start = document.line_start(line);
            let text = document.line(line);
            let mut column = 0;
            for (offset, grapheme) in text.grapheme_indices(true) {
                let end = column + cell_width(grapheme, column);
                let bytes = start + offset..start + offset + grapheme.len();
                let overlaps = |range: &std::ops::Range<usize>| {
                    range.start < bytes.end && bytes.start < range.end
                };
                let mark = if selection.as_ref().is_some_and(overlaps)
                    || block_row.is_some_and(|block| block.covers_columns(column, end - column))
                {
                    TerminalMark::Selection
                } else if yank
                    .is_some_and(|shape| shape.covers(line, bytes.start, column, end - column))
                {
                    TerminalMark::Yank
                } else if hits
                    .get(hits.partition_point(|hit| hit.end <= bytes.start))
                    .is_some_and(overlaps)
                {
                    TerminalMark::Search
                } else {
                    TerminalMark::None
                };
                for cell in &mut marks[column..end.min(right)] {
                    *cell = (*cell).max(mark);
                }
                column = end;
                if column >= right {
                    break;
                }
            }
            if text.is_empty()
                && selection
                    .as_ref()
                    .is_some_and(|range| range.contains(&start))
            {
                marks[0] = TerminalMark::Selection;
            } else if text.is_empty()
                && yank.is_some_and(|shape| shape.covers_empty_line(line, start))
            {
                marks[0] = marks[0].max(TerminalMark::Yank);
            }
            rows.push(marks);
        }
        Self { rows }
    }

    fn paint(&self, theme: &Theme, row: usize, column: usize, width: usize, style: Style) -> Style {
        let mark = self
            .rows
            .get(row)
            .and_then(|marks| marks.get(column..column + width))
            .and_then(|marks| marks.iter().max())
            .copied()
            .unwrap_or_default();
        let background = match mark {
            TerminalMark::None => return style,
            TerminalMark::Search => theme.search_match,
            TerminalMark::Yank => return style.bg(theme.picker_selection.into()),
            TerminalMark::Selection => theme.selection,
        };
        style
            .bg(background.into())
            .remove_modifier(Modifier::REVERSED)
    }
}

fn input_mode_label(mode: Mode, width: u16) -> &'static str {
    use crate::editing::selection::SelectionKind;
    if width <= 12
        && let Mode::Visual(kind) = mode
    {
        return match (kind, width <= 7) {
            (SelectionKind::Characterwise, true) => "VC",
            (SelectionKind::Linewise, true) => "VL",
            (SelectionKind::Blockwise, true) => "VB",
            (SelectionKind::Characterwise, false) => "V-CHAR",
            (SelectionKind::Linewise, false) => "V-LINE",
            (SelectionKind::Blockwise, false) => "V-BLOCK",
        };
    }
    match mode {
        Mode::Normal => "NORMAL",
        Mode::Insert => "INSERT",
        Mode::Command => "COMMAND",
        Mode::Visual(crate::editing::selection::SelectionKind::Linewise) => "VISUAL LINE",
        Mode::Visual(crate::editing::selection::SelectionKind::Blockwise) => "VISUAL BLOCK",
        Mode::Visual(_) => "VISUAL",
    }
}

fn clear_overlay(frame: &mut Frame, rect: Rect, theme: &Theme) {
    frame.render_widget(Clear, rect);
    frame.buffer_mut().set_style(
        rect,
        Style::default()
            .fg(theme.overlay_foreground.into())
            .bg(theme.overlay_background.into()),
    );
}

fn command_prompt_area(area: Rect, rows: u16) -> Rect {
    let width = area.width.min(52);
    let border = width >= 5 && area.height >= 3;
    let base = if border { 3 } else { 1 };
    let top = (area.height / 4)
        .saturating_sub(base / 2)
        .min(area.height - base);
    let rows = if border {
        rows.min(area.height - top - base)
    } else {
        0
    };
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + top,
        width,
        base + rows,
    )
}

fn search_hit_row(workspace: &Workspace, pane: Rect, caret: Position) -> Option<Rect> {
    let document = &workspace.document;
    let hit = workspace.view.search_preview_hit(document.revision())?;
    let mut at = workspace.view.cursor;
    let end = hit.end.min(document.line_end(document.line_of(at)));
    let available = usize::from(pane.right().saturating_sub(caret.x));
    let mut width = 0;
    while at < end && width < available {
        let next = document.next_grapheme(at);
        if next <= at {
            break;
        }
        // A tab uses at most TAB_WIDTH cells regardless of the wrap anchor.
        width += crate::editing::columns::cell_width(&document.slice(at..next), 0);
        at = next;
    }
    Some(Rect::new(
        caret.x,
        caret.y,
        width.clamp(1, available.max(1)) as u16,
        1,
    ))
}

fn search_prompt_area(area: Rect, target: Option<Rect>, rows: u16) -> Rect {
    let mut rect = command_prompt_area(area, rows);
    if let Some(target) = target.filter(|target| rect.intersects(*target)) {
        // Keep the hit visible without resizing the editor or using another row when cramped.
        let below = target.y + 1;
        if below + rect.height <= area.bottom() {
            rect.y = below;
        } else if target.y >= area.y + rect.height {
            rect.y = target.y - rect.height;
        } else if area.height > 1 {
            let above = target.y - area.y;
            let below_room = area.bottom() - below;
            let room = above.max(below_room);
            rect.height = if room >= 3 { room } else { 1 };
            rect.y = if above >= below_room {
                target.y - rect.height
            } else {
                below
            };
        }
    }
    rect
}

fn explorer_git_mark(
    mark: crate::workspace::GitMark,
    theme: &Theme,
) -> (&'static str, crate::theme::ThemeColor) {
    use crate::workspace::GitMark;
    match mark {
        GitMark::Untracked => ("?", theme.picker_muted),
        GitMark::Staged => ("●", theme.virtual_text.hint_foreground),
        GitMark::Modified => ("○", theme.git.changed),
        GitMark::Deleted => ("-", theme.git.deleted),
        GitMark::Conflict => ("!", theme.git.deleted),
    }
}

fn disk_comparison_line(line: &str, column: usize, width: usize) -> Line<'static> {
    let (text, ending) = if let Some(text) = line.strip_suffix("\r\n") {
        (text, " ␍↵")
    } else if let Some(text) = line.strip_suffix('\n') {
        (text, " ↵")
    } else {
        (line, " ⟨EOF⟩")
    };
    let mut rendered = String::new();
    let mut cells = 0;
    for grapheme in text
        .graphemes(true)
        .skip(column)
        .chain(ending.graphemes(true))
    {
        let grapheme = safe_text(grapheme);
        cells += display_width(&grapheme, 0);
        if cells >= width {
            rendered.push('…');
            break;
        }
        rendered.push_str(&grapheme);
    }
    Line::from(rendered)
}

fn paint_command_prompt(
    frame: &mut Frame,
    rect: Rect,
    prompt: PromptView<'_>,
    search_mode: Option<(&str, &str)>,
    suggestions: Option<crate::workspace::PromptSuggestions<'_>>,
    save_path: bool,
    theme: &Theme,
) {
    clear_overlay(frame, rect, theme);
    let body = if rect.height >= 3 {
        let block =
            Block::bordered().border_style(Style::default().fg(theme.overlay_border.into()));
        let input = block.inner(rect);
        frame.render_widget(block, rect);
        if let Some((title, mode)) = search_mode {
            if input.width >= 20 {
                picker::title_at(
                    frame.buffer_mut(),
                    Rect::new(input.x, rect.y, input.width, 1),
                    title,
                    Some(mode),
                    theme,
                );
            } else {
                frame.buffer_mut().set_stringn(
                    input.x,
                    rect.y,
                    mode,
                    usize::from(input.width),
                    Style::default().fg(theme.picker_accent.into()),
                );
            }
        }
        input
    } else {
        rect
    };
    let input = Rect { height: 1, ..body };
    let prefix = prompt.prefix;
    let cursor = paint_input(frame.buffer_mut(), input, prompt, theme);
    if let Some(list) = suggestions {
        let visible = usize::from(body.height.saturating_sub(1));
        let start = list
            .selected
            .map_or(0, |index| (index + 1).saturating_sub(visible));
        let buffer = frame.buffer_mut();
        let hints: &[&str] = if save_path && rect.height >= 3 {
            if list.selected.is_some() {
                &[
                    " Save as · Esc restore · Tab keep ",
                    " Save as · Esc restore ",
                    " Save as ",
                ]
            } else {
                &[
                    " Save as · Enter writes · Ctrl-c cancel ",
                    " Save as · Ctrl-c cancel ",
                    " Save as ",
                ]
            }
        } else if visible == 0 || list.rows.is_empty() || search_mode.is_some() {
            &[]
        } else if prefix == ':' {
            if list.selected.is_some() {
                &[
                    " Esc restore · Tab keep · Enter runs input ",
                    " Esc restore · Tab keep · Enter runs ",
                    " Esc restore · Tab keep ",
                    " Esc restore ",
                ]
            } else if list.tab_fills() {
                &[
                    " ↑↓ preview · Tab fill · Enter runs input ",
                    " ↑↓ preview · Tab fill · Enter runs ",
                    " ↑↓ preview · Tab fill ",
                    " ↑↓ preview ",
                ]
            } else {
                &[" ↑↓ preview · Enter runs input ", " ↑↓ preview "]
            }
        } else {
            &[
                " ↑↓ browse · Tab copy · Enter runs input ",
                " Tab copy · Enter runs input ",
            ]
        };
        if let Some(hint) = hints
            .iter()
            .find(|hint| display_width(hint, 0) <= usize::from(body.width))
        {
            buffer.set_stringn(
                body.x,
                rect.y,
                *hint,
                usize::from(body.width),
                Style::default().fg(theme.overlay_muted.into()),
            );
        }
        let mut footer_x = body.x;
        if visible > 0 && list.rows.len() > visible {
            let count = format!(" {}–{} of {} ", start + 1, start + visible, list.rows.len());
            footer_x = footer_x.saturating_add(display_width(&count, 0) as u16);
            buffer.set_stringn(
                body.x,
                rect.bottom() - 1,
                count,
                usize::from(body.width),
                Style::default().fg(theme.overlay_muted.into()),
            );
        }
        if rect.height >= 3
            && let Some(directory) = list.path_directory()
        {
            let width = usize::from(body.right().saturating_sub(footer_x));
            if width > 0 {
                buffer.set_stringn(
                    footer_x,
                    rect.bottom() - 1,
                    history_label(&directory.to_string_lossy(), width),
                    width,
                    Style::default().fg(theme.overlay_muted.into()),
                );
            }
        }
        for (offset, text) in list.rows.iter().skip(start).take(visible).enumerate() {
            let y = body.y + 1 + offset as u16;
            let index = start + offset;
            let style = if list.selected == Some(index) {
                Style::default()
                    .fg(theme.overlay_foreground.into())
                    .bg(theme.picker_selection.into())
            } else {
                Style::default().fg(theme.overlay_muted.into())
            };
            buffer.set_style(Rect::new(body.x, y, body.width, 1), style);
            let glyph = if matches!(prefix, ':' | '/' | '?') {
                prefix
            } else {
                ' '
            };
            buffer.set_stringn(body.x, y, glyph.to_string(), 1, style);
            let mut width = usize::from(body.width.saturating_sub(1));
            if prefix == ':' && body.width >= 8 {
                let completion = list.is_completion(index);
                let label = match (completion, list.path_completions, body.width >= 24) {
                    (true, true, true) => "Path",
                    (true, true, false) => "P",
                    (true, false, true) => "Built-in",
                    (true, false, false) => "B",
                    (false, _, true) => "History",
                    (false, _, false) => "H",
                };
                buffer.set_stringn(
                    body.right() - label.len() as u16,
                    y,
                    label,
                    label.len(),
                    if completion {
                        style.fg(theme.picker_accent.into())
                    } else {
                        style
                    },
                );
                width -= label.len() + 1;
            }
            buffer.set_stringn(body.x + 1, y, history_label(text, width), width, style);
        }
    }
    frame.set_cursor_position(cursor);
}

fn breadcrumbs_for_status(
    workspace: &Workspace,
    syntax: Option<&Syntax>,
    budget: usize,
) -> Option<String> {
    use crate::document::rendered_markdown::heading_trail;

    let document = &workspace.document;
    if !document.is_pi()
        && !document.is_nest()
        && let Some(headings) = document
            .rendered_markdown()
            .map(|rendered| rendered.headings.as_slice())
            .or_else(|| {
                syntax?.markdown_headings(workspace.active_document_id(), document.revision())
            })
    {
        return breadcrumb_label(
            heading_trail(headings, workspace.view.cursor)
                .into_iter()
                .map(|heading| ("#", heading.title.as_str())),
            budget,
        );
    }
    breadcrumb_label(
        workspace
            .breadcrumbs()
            .into_iter()
            .map(|scope| (symbol_icon(scope.kind), scope.name.as_str())),
        budget,
    )
}

fn symbol_icon(kind: u8) -> &'static str {
    const ICONS: [&str; 27] = [
        "", "󰈙", "", "󰌗", "", "󰌗", "󰆧", "", "", "", "󰕘", "󰕘", "󰊕", "󰆧", "󰏿", "󰀬", "󰎠", "◩",
        "󰅪", "󰅩", "󰌋", "󰟢", "", "󰌗", "", "󰆕", "󰊄",
    ];
    if kind == 255 {
        "󰉨"
    } else {
        ICONS.get(usize::from(kind)).copied().unwrap_or("")
    }
}

fn breadcrumb_label<'a>(
    crumbs: impl IntoIterator<Item = (&'a str, &'a str)>,
    budget: usize,
) -> Option<String> {
    let labels: Vec<_> = crumbs
        .into_iter()
        .map(|(icon, name)| {
            let name = safe_text(name);
            if icon.is_empty() {
                name
            } else {
                format!("{icon} {name}")
            }
        })
        .collect();
    for from in 0..labels.len() {
        let path = labels[from..].join(" > ");
        let path = if from == 0 {
            path
        } else {
            format!("… > {path}")
        };
        if display_width(&path, 0) <= budget {
            return Some(path);
        }
    }
    None
}

fn history_label(text: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;

    let text = safe_text(text);
    if text.width() <= width || width == 0 {
        return text;
    }
    let head_budget = width / 2;
    let tail_budget = width - head_budget - 1;
    let mut head_end = 0;
    let mut cells = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        cells += grapheme.width();
        if cells > head_budget {
            break;
        }
        head_end = index + grapheme.len();
    }
    let mut tail_start = text.len();
    cells = 0;
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        cells += grapheme.width();
        if cells > tail_budget {
            break;
        }
        tail_start = index;
    }
    format!("{}…{}", &text[..head_end], &text[tail_start..])
}

/// Show as much of the input as fits around its cursor.
fn paint_input(buffer: &mut Buffer, area: Rect, prompt: PromptView<'_>, theme: &Theme) -> Position {
    let mut prefix_bytes = [0; 4];
    let prefix = match prompt.prefix {
        '\0' => "",
        '*' => "Grep: ",
        '+' => "Grep Word: ",
        'R' => "Rename: ",
        prefix => prefix.encode_utf8(&mut prefix_bytes),
    };
    let mut remaining = usize::from(area.width).saturating_sub(prefix.len() + 1);
    let mut start = prompt.cursor;
    for (at, g) in prompt.text[..prompt.cursor].grapheme_indices(true).rev() {
        let width = display_width(&safe_text(g), 0);
        if width > remaining {
            break;
        }
        remaining -= width;
        start = at;
    }
    let (mut x, _) = buffer.set_stringn(
        area.x,
        area.y,
        prefix,
        usize::from(area.width),
        Style::default(),
    );
    let mut caret = None;
    for (at, g) in prompt.text[start..].grapheme_indices(true) {
        let at = start + at;
        if at == prompt.cursor {
            caret = Some(x);
        }
        if x >= area.right() {
            break;
        }
        let selected = prompt
            .selection
            .as_ref()
            .is_some_and(|range| range.contains(&at));
        let style = if selected {
            Style::default()
                .bg(theme.selection.into())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let (end, _) = buffer.set_stringn(
            x,
            area.y,
            safe_text(g),
            usize::from(area.right() - x),
            style,
        );
        if end == x {
            break;
        }
        if selected {
            buffer.set_style(Rect::new(x, area.y, end - x, 1), style);
        }
        x = end;
    }
    Position::new(caret.unwrap_or(x).min(area.right() - 1), area.y)
}

fn refactor_area(area: Rect) -> Rect {
    // Rename confirmation is a distinct review, not a searchable picker.
    let eighty_percent = |span| (u32::from(span) * 4 / 5) as u16;
    let wide = area.width >= 120;
    let width = if wide {
        eighty_percent(area.width).max(120)
    } else {
        (area.width / 2).max(80)
    };
    let height = eighty_percent(area.height).max(if wide { 5 } else { 30 });
    // Leave a cell of breathing room per side where it doesn't cost the
    // minimum space for borders, a prompt, a result, and a footer.
    let width = width.min(area.width.saturating_sub(2).max(area.width.min(4)));
    let height = height.min(area.height.saturating_sub(2).max(area.height.min(5)));
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

struct DocumentStyle<'a> {
    theme: &'a Theme,
    highlights: syntax::Layers<'a>,
    focused: bool,
    explorer: Option<(&'a Workspace, crate::workspace::DocumentId)>,
    guide: Option<(
        &'a mut indent_guides::ActiveGuide,
        Instant,
        indent_guides::GuideOwner,
    )>,
    bracket_mode: Option<Mode>,
    git: Option<&'a GitChanges>,
    coverage: Option<&'a FileCoverage>,
    spelling: &'a [std::ops::Range<usize>],
    occurrences: &'a [std::ops::Range<usize>],
    argument: Option<std::ops::Range<usize>>,
    yank: Option<&'a crate::workspace::YankShape>,
    surround: Option<&'a std::ops::Range<usize>>,
    substitution: Option<&'a [std::ops::Range<usize>]>,
}

fn paint_pane(
    frame: &mut Frame,
    area: Rect,
    document: &Document,
    view: &DocumentView,
    viewport: &Viewport,
    history: Option<usize>,
    colors: DocumentStyle<'_>,
) -> Option<Position> {
    let focused = colors.focused;
    if let Some(selected) = history {
        history::paint(frame, area, document, selected, colors.theme);
    } else {
        paint_document(
            frame.buffer_mut(),
            area,
            document,
            view,
            viewport,
            colors,
            None,
        );
    }
    if !focused || history.is_some() {
        return None;
    }
    viewport
        .caret
        .map(|(column, row)| Position::new(area.x + column, area.y + row))
}

fn paint_quickfix(
    frame: &mut Frame,
    rect: Rect,
    workspace: &mut Workspace,
    theme: &Theme,
) -> Option<Position> {
    if rect.width == 0 || rect.height < 2 {
        return None;
    }
    let focused = workspace.quickfix_focused();
    let active_row = workspace.quickfix_highlighted_row();
    let (buffer, syntax) = workspace.prepare_quickfix_buffer(rect.width, rect.height)?;
    let (document, view) = (&buffer.document, &buffer.view);
    let viewport = view.viewport()?;
    let gutter = viewport.gutter.min(rect.width);
    for (row, style) in [
        (
            focused.then(|| buffer.cursor_line()),
            Style::default().bg(theme.picker_preview_line.into()),
        ),
        (
            active_row,
            Style::default()
                .bg(theme.picker_selection.into())
                .add_modifier(Modifier::BOLD),
        ),
    ] {
        if let Some(row) = row.and_then(|row| row.checked_sub(view.top_line))
            && row < usize::from(rect.height)
        {
            frame.buffer_mut().set_style(
                Rect::new(rect.x + gutter, rect.y + row as u16, rect.width - gutter, 1),
                style,
            );
        }
    }
    paint_pane(
        frame,
        rect,
        document,
        view,
        viewport,
        None,
        DocumentStyle {
            theme,
            highlights: syntax::Layers {
                syntax,
                semantic: &[],
            },
            focused,
            explorer: None,
            guide: None,
            bracket_mode: None,
            git: None,
            coverage: None,
            spelling: &[],
            occurrences: &[],
            argument: None,
            yank: buffer.yank_shape().filter(|_| focused),
            surround: None,
            substitution: None,
        },
    )
}

fn clipped_status_path(path: &str, pin: Option<&str>, width: usize) -> String {
    let path = safe_text(path);
    // Leave room for an ellipsis and some identity on each side of the bracket.
    if let Some(root) = pin
        && let Some(budget) = width.checked_sub("[pin: ] ".len()).filter(|&n| n >= 4)
    {
        let basename = path.rsplit('/').next().unwrap_or(&path);
        let basename_width = display_width(basename, 0);
        let root = buffer_row::identity_suffix(root, budget - basename_width.clamp(2, budget - 2));
        let remaining = budget - display_width(&root, 0);
        let file = if remaining <= basename_width {
            basename
        } else {
            &path
        };
        let file = buffer_row::identity_suffix(file, remaining);
        format!("[pin: {root}] {file}")
    } else {
        buffer_row::identity_suffix(&path, width)
    }
}

fn safe_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '�' } else { c })
        .collect()
}

fn paint_table_band(
    buffer: &mut Buffer,
    (x, y): (u16, u16),
    document: &crate::document::Document,
    table: &crate::workspace::WrappedTableLine,
    band: usize,
    style_at: impl Fn(usize, usize, usize, usize) -> Style,
) {
    if table.rule() {
        let mut rule: Vec<_> = "─".repeat(table.width()).chars().collect();
        for separator in table.separators() {
            rule[separator] = '┼';
        }
        buffer.set_string(x, y, rule.into_iter().collect::<String>(), Style::default());
        return;
    }
    for separator in table.separators() {
        buffer.set_string(x + separator as u16, y, "│", Style::default());
    }
    for fragment in table.fragments(band) {
        let text = document.slice(fragment.text.clone());
        let mut column = 0;
        for (byte, grapheme) in text.grapheme_indices(true) {
            let cells = crate::editing::columns::cell_width(grapheme, fragment.x + column);
            if column + cells > fragment.width {
                break;
            }
            let at = fragment.text.start + byte;
            let style = style_at(
                at,
                at + grapheme.len(),
                fragment.logical_column + column,
                cells,
            );
            let glyph = if grapheme.chars().any(char::is_control) {
                "�"
            } else {
                grapheme
            };
            let glyph_x = x + (fragment.x + column) as u16;
            buffer.set_stringn(glyph_x, y, glyph, cells, style);
            buffer.set_style(Rect::new(glyph_x, y, cells as u16, 1), style);
            column += cells;
        }
    }
}

fn markdown_style(theme: &Theme, mut style: Style, marks: u8, color: bool) -> Style {
    use crate::document::rendered_markdown::Mark;
    let has = |mark: Mark| marks & mark as u8 != 0;
    if has(Mark::Heading) || has(Mark::Strong) {
        style = style.add_modifier(Modifier::BOLD);
    }
    if has(Mark::Quote) || has(Mark::Emphasis) {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if has(Mark::Link) {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if color {
        let tone = if has(Mark::PiAssistant) {
            Some(theme.syntax.keyword)
        } else if has(Mark::PiUser) {
            Some(theme.syntax.function)
        } else if has(Mark::Code) {
            Some(theme.syntax.string)
        } else if has(Mark::Link) || has(Mark::Heading) {
            Some(theme.syntax.function)
        } else if has(Mark::Quote) {
            Some(theme.syntax.comment)
        } else {
            None
        };
        if let Some(tone) = tone {
            style = style.fg(tone.into());
        }
    }
    style
}

fn pi_text_style(
    theme: &Theme,
    mut style: Style,
    tone: crate::document::rendered_markdown::PiTone,
    color: bool,
) -> Style {
    use crate::document::rendered_markdown::PiTone;
    use PiTone::*;
    let (foreground, modifier) = match tone {
        Plain => return style,
        Tool => (theme.syntax.operator, Modifier::BOLD),
        Path | Field => (theme.syntax.function, Modifier::empty()),
        Live => (theme.progress_task, Modifier::empty()),
        Notice => (theme.virtual_text.warn_foreground, Modifier::empty()),
        Success => (theme.git.added, Modifier::empty()),
        Trouble => (theme.git.deleted, Modifier::BOLD),
        Muted => (theme.overlay_muted, Modifier::empty()),
        Thinking => (theme.syntax.keyword, Modifier::ITALIC),
        Compaction => (theme.syntax.r#type, Modifier::BOLD),
        Addition => (theme.git.added, Modifier::empty()),
        Deletion => (theme.git.deleted, Modifier::empty()),
    };
    style = style.add_modifier(modifier);
    if color {
        style = style.fg(foreground.into());
    }
    style
}

fn paint_document(
    buffer: &mut Buffer,
    area: Rect,
    document: &Document,
    view: &DocumentView,
    viewport: &Viewport,
    DocumentStyle {
        theme,
        highlights,
        focused,
        explorer,
        guide,
        bracket_mode,
        git,
        coverage,
        spelling,
        occurrences,
        argument,
        yank,
        surround,
        substitution,
    }: DocumentStyle<'_>,
    projection: Option<&[git_diff::WorkingRow]>,
) {
    let gutter = viewport.gutter;
    let wrapped = viewport.wrapped.as_ref();
    let number_style = Style::default().fg(theme.line_number.into());
    let current_number_style = Style::default().fg(theme.current_line_number.into());
    let cursor_line = document.line_of(view.cursor);
    let number_width = usize::from(gutter.saturating_sub(1));
    let text_width = area.width.saturating_sub(gutter) as usize;
    let code_guide = document
        .source_path()
        .and_then(|path| path.extension())
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext,
                "rs" | "py"
                    | "pyi"
                    | "lua"
                    | "toml"
                    | "js"
                    | "ts"
                    | "jsx"
                    | "tsx"
                    | "c"
                    | "h"
                    | "cc"
                    | "cpp"
                    | "hpp"
                    | "go"
                    | "zig"
                    | "sh"
                    | "bash"
                    | "java"
                    | "rb"
                    | "php"
                    | "swift"
                    | "kt"
            )
        });
    const GUIDE_COLUMN: usize = 99;
    let guide_style = Style::default().bg(theme.overlay_background.into());
    let selection_style = Style::default()
        .bg(theme.selection.into())
        .add_modifier(Modifier::BOLD);
    let search_style = Style::default()
        .bg(theme.search_match.into())
        .fg(theme.foreground.into());
    let bracket_style = Style::default()
        .bg(theme.bracket_match.into())
        .add_modifier(Modifier::BOLD);
    let brackets = bracket_mode.and_then(|mode| {
        visible_bracket_pair(
            document,
            view.cursor,
            view.top_line..view.top_line + usize::from(area.height),
            mode == Mode::Insert,
        )
    });
    let top =
        document.line_start(view.top_line) + wrapped.map_or(0, |layout| layout.rows[0].start.byte);
    let before = |hit: &std::ops::Range<usize>, start| {
        hit.end < start || (hit.end == start && !hit.is_empty())
    };
    let search_ranges = substitution.unwrap_or_else(|| view.search_highlights(document.revision()));
    let preview_cursor = view
        .search_preview_hit(document.revision())
        .map(|_| view.cursor);
    let mut hits = &search_ranges[search_ranges.partition_point(|hit| before(hit, top))..];
    let mut errors = document
        .diagnostics()
        .iter()
        .filter(|issue| issue.severity == Severity::Error)
        .peekable();
    let mut underline_end = 0;
    let mut error_at = |start, end| {
        while errors.peek().is_some_and(|issue| issue.range.start < end) {
            let range = &errors.next().unwrap().range;
            underline_end = underline_end.max(range.end.max(range.start + 1));
        }
        underline_end > start
    };
    let underline_color = Color::from(theme.virtual_text.error_foreground);
    let mut search_hits = |start, end| {
        while let Some(hit) = hits.first() {
            if before(hit, start) {
                hits = &hits[1..];
            } else {
                return hit.start < end;
            }
        }
        false
    };
    let block = substitution
        .is_none()
        .then(|| view.visual_block(document))
        .flatten();
    let selection_range = view
        .selection
        .filter(|_| block.is_none() && substitution.is_none())
        .map(|selection| selection.range(document, view.cursor))
        .or_else(|| surround.cloned())
        .or(argument);
    let guide_color = Color::from(theme.indent_guide);
    let unit = match document.indent_unit() {
        "\t" => TAB_WIDTH,
        spaces => spaces.len(),
    };
    let depths = indent_guides::depths(document, view.top_line, area.height as usize);
    let active_guide = cursor_line
        .checked_sub(view.top_line)
        .filter(|_| focused)
        .and_then(|row| indent_guides::active_guide(&depths, row, unit))
        .map(|(column, rows)| (column, rows.start + view.top_line..rows.end + view.top_line));
    let active_guide = if let Some((state, now, owner)) = guide {
        state.observe(owner, active_guide, now)
    } else {
        active_guide
    };
    let active_guide_color = Color::from(theme.active_indent_guide);
    let visible = projection.map_or_else(
        || wrapped.map_or(depths.len(), |layout| layout.rows.len()),
        <[_]>::len,
    );
    let mut table_cache = None;
    for row in 0..visible {
        let base = if let Some(rows) = projection {
            let Some(part) = rows[row].working else {
                continue;
            };
            if part.added.is_some() {
                buffer.set_style(
                    Rect::new(area.x, area.y + row as u16, area.width, 1),
                    Style::default().bg(theme.git.added_background.into()),
                );
            }
            part.viewport_row
        } else {
            row
        };
        let segment = wrapped.map(|layout| layout.rows[base]);
        if segment.is_some_and(|row| row.start.picture_row != 0) {
            continue;
        }
        let line = segment.map_or(view.top_line + base, |segment| segment.start.line);
        let depth = depths[line - view.top_line];
        let y = area.y + row as u16;
        let continuation = segment.is_some_and(|segment| segment.start.byte > 0);
        let last_segment = segment.is_none_or(|segment| segment.last);
        let (label, number_style) = if line == cursor_line {
            (
                format!("{:<number_width$} ", line + 1),
                current_number_style,
            )
        } else {
            (
                format!("{:>number_width$} ", line.abs_diff(cursor_line)),
                number_style,
            )
        };
        if !continuation {
            buffer.set_stringn(
                area.x,
                y,
                &label,
                area.width.min(gutter) as usize,
                number_style,
            );
        }
        let ordinal = projection.map_or(Some(line), |rows| {
            rows[row].working.and_then(|part| part.added)
        });
        coverage::shade_line_number(
            buffer,
            Rect::new(area.x, y, (number_width as u16).min(area.width), 1),
            coverage.zip(ordinal),
            line == cursor_line,
            theme,
        );
        if gutter > 0 && gutter <= area.width {
            let x = area.x + gutter - 1;
            let sign = git
                .and_then(|changes| changes.sign(line))
                .filter(|sign| !continuation || matches!(sign, GitSign::Added | GitSign::Changed));
            if let Some(sign) = sign {
                let (glyph, color) = match sign {
                    GitSign::Added => ("┃", theme.git.added),
                    GitSign::Changed => ("┃", theme.git.changed),
                    GitSign::Deleted => ("▁", theme.git.deleted),
                    GitSign::TopDeleted => ("▔", theme.git.deleted),
                    GitSign::ChangedDeleted => ("~", theme.git.changed),
                };
                buffer.set_stringn(x, y, glyph, 1, Style::default().fg(color.into()));
            }
        }
        if let Some(span) = document.annotation_on_line(line)
            && let crate::document::RichPart::Annotation { label } = &span.part
        {
            let selected = selection_range
                .as_ref()
                .is_some_and(|range| range.start < span.range.end && span.range.start < range.end)
                || block
                    .as_ref()
                    .is_some_and(|block| block.lines.contains(&line) && block.covers_columns(0, 1));
            let yanked = yank.is_some_and(|shape| shape.covers(line, span.range.start, 0, 1));
            pi::paint_annotation_row(
                buffer,
                Rect::new(area.x + gutter, y, text_width as u16, 1),
                label,
                selected || yanked,
                theme,
            );
            continue;
        }
        if let Some(band) = segment.and_then(|segment| segment.table_band) {
            if !matches!(&table_cache, Some((cached_line, _)) if *cached_line == line) {
                table_cache = crate::workspace::WrappedTableLine::new(document, line, text_width)
                    .map(|table| (line, table));
            }
            if let Some((_, table)) = &table_cache {
                paint_table_band(
                    buffer,
                    (area.x + gutter, y),
                    document,
                    table,
                    band,
                    |at, end, column, cells| {
                        let selected = selection_range
                            .as_ref()
                            .is_some_and(|range| range.start < end && at < range.end)
                            || block.as_ref().is_some_and(|block| {
                                block.lines.contains(&line)
                                    && block.columns.start < column + cells
                                    && (block.to_eol || column < block.columns.end)
                            });
                        let hit =
                            search_ranges.get(search_ranges.partition_point(|hit| before(hit, at)));
                        let matched = hit.is_some_and(|hit| hit.start < end);
                        let style = if selected {
                            selection_style
                        } else if yank.is_some_and(|shape| shape.covers(line, at, column, cells)) {
                            Style::default().bg(theme.picker_selection.into())
                        } else if matched {
                            search_style
                        } else if brackets.is_some_and(|pair| pair.contains(&at)) {
                            bracket_style
                        } else {
                            Style::default()
                        };
                        let rendered = document
                            .rendered_markdown()
                            .expect("table bands come from rendered Markdown");
                        let style = markdown_style(
                            theme,
                            style,
                            rendered.marks_at(at),
                            !matched || selected,
                        );
                        if preview_cursor == Some(at) {
                            style.add_modifier(Modifier::REVERSED)
                        } else {
                            style
                        }
                    },
                );
                continue;
            }
        }
        let indent = segment.map_or(0, |segment| segment.indent);
        let x_text = area.x + gutter + indent as u16;
        let width = segment.map_or(text_width, |segment| segment.width) - indent;
        let line_start = document.line_start(line);
        let horizontal_table = viewport
            .horizontal_table
            .as_ref()
            .is_some_and(|table| table.contains(&line_start));
        let (text, start, mut column, left) = if let Some(segment) = segment.filter(|_| {
            viewport.wraps_prose() && viewport.horizontal_label != Some(base) && !horizontal_table
        }) {
            let start = line_start + segment.start.byte;
            (
                document.slice(start..line_start + segment.end),
                start,
                segment.start.column,
                segment.start.column,
            )
        } else {
            (document.line(line), line_start, 0, view.left_column)
        };
        use crate::workspace::RowKind;
        let explorer_row =
            explorer.and_then(|(workspace, id)| workspace.explorer_row_status(id, line, &text));
        let decoration = explorer_row.map(|row| {
            let (icon, icon_style) = match row.kind {
                RowKind::Directory { expanded } => (
                    if expanded { "󰝰" } else { "󰉋" },
                    Style::default().fg(theme.overlay_border.into()),
                ),
                RowKind::Trash => ("×", Style::default().fg(theme.git.deleted.into())),
                RowKind::NewFile => ("+", Style::default().fg(theme.git.added.into())),
                RowKind::NewDirectory => ("⊞", Style::default().fg(theme.git.added.into())),
                RowKind::File | RowKind::Rename => picker::icon(row.name, theme),
            };
            let color = match row.kind {
                RowKind::NewFile | RowKind::NewDirectory => Some(theme.git.added),
                RowKind::Rename => Some(theme.git.changed),
                RowKind::Trash => Some(theme.git.deleted),
                _ => row.git.map(|mark| explorer_git_mark(mark, theme).1),
            };
            (row, icon, icon_style, color)
        });
        if let Some(row) = explorer_row {
            let background = if focused && line == cursor_line {
                Some(theme.picker_selection)
            } else if row.followed {
                Some(theme.overlay_background)
            } else {
                None
            };
            if let Some(color) = background {
                buffer.set_style(
                    Rect::new(x_text, y, width as u16, 1),
                    Style::default().bg(color.into()),
                );
            }
        }
        let guide = code_guide && (left..left + width).contains(&GUIDE_COLUMN);
        if guide {
            buffer.set_style(
                Rect::new(x_text + (GUIDE_COLUMN - left) as u16, y, 1, 1),
                guide_style,
            );
        }
        let selected_line = view.selection.is_some_and(|selection| {
            let anchor = document.line_of(selection.anchor);
            selection.kind == crate::editing::selection::SelectionKind::Linewise
                && (anchor.min(cursor_line)..=anchor.max(cursor_line)).contains(&line)
        });
        let block_row = block.as_ref().filter(|block| block.lines.contains(&line));
        if let Some(block) = block_row
            && !block.to_eol
        {
            let start = block.columns.start.max(left);
            let mut end = block.columns.end.min(left + width);
            if segment.is_some_and(|segment| !segment.last) {
                // A wide glyph may wrap before the last cell of this segment.
                // That unused cell is not part of the selected rectangle.
                end = end.min(column + display_width(&text, column));
            }
            if start < end {
                buffer.set_style(
                    Rect::new(x_text + (start - left) as u16, y, (end - start) as u16, 1),
                    selection_style,
                );
            } else if width != 0
                && line == cursor_line
                && focused
                && segment.is_some_and(|segment| segment.last)
                && start >= left + width
                && column + display_width(&text, column) < left + width
            {
                // The active virtual column is beyond this wrapped row. Mark
                // the last blank cell, where the caret is already clipped.
                buffer.set_style(
                    Rect::new(x_text + width as u16 - 1, y, 1, 1),
                    selection_style,
                );
            }
        }
        let hidden = left.min(text.len());
        let skip = if segment.is_none() && decoration.is_none()
            // A non-ASCII byte at the boundary may continue the last ASCII grapheme.
            && text.as_bytes().get(hidden).is_none_or(u8::is_ascii)
            && crate::editing::columns::printable_ascii(&text.as_bytes()[..hidden])
        {
            column = hidden;
            hidden
        } else {
            0
        };
        for (local, g) in text[skip..].grapheme_indices(true) {
            let offset = skip + local;
            let cells = display_width(g, column);
            let selected = selected_line
                || block_row.is_some_and(|block| block.covers_columns(column, cells))
                || selection_range
                    .as_ref()
                    .is_some_and(|range| range.contains(&(start + offset)));
            if column >= left + width {
                break;
            }
            let matched = search_hits(start + offset, start + offset + g.len());
            let paired = brackets.is_some_and(|pair| pair.contains(&(start + offset)));
            let at = start + offset;
            let underlined = error_at(at, at + g.len());
            let misspelled = spelling
                .get(spelling.partition_point(|span| span.end <= at))
                .is_some_and(|span| span.start < at + g.len());
            let mut style = if selected {
                selection_style
            } else if yank.is_some_and(|shape| shape.covers(line, at, column, cells)) {
                Style::default().bg(theme.picker_selection.into())
            } else if matched {
                search_style
            } else if paired {
                bracket_style
            } else if occurrences
                .get(occurrences.partition_point(|range| range.end <= at))
                .is_some_and(|range| range.contains(&at))
            {
                Style::default().bg(theme.symbol_occurrence.into())
            } else if guide && (column..column + cells).contains(&GUIDE_COLUMN) {
                guide_style
            } else {
                Style::default()
            };
            let mut glyph = g;
            if let Some((row, icon, icon_style, color)) = decoration {
                if offset + g.len() + 1 == row.prefix {
                    glyph = icon;
                    if !selected && !matched {
                        style = style.patch(icon_style);
                    }
                }
                if offset >= row.prefix {
                    if let Some(color) = color
                        && !selected
                        && !matched
                    {
                        style = style.fg(color.into());
                    }
                    if matches!(row.kind, RowKind::Trash) {
                        style = style.add_modifier(Modifier::CROSSED_OUT);
                    }
                }
            }
            if let Some(rendered) = document.rendered_markdown() {
                style = markdown_style(theme, style, rendered.marks_at(at), !matched || selected);
            }
            style = pi_text_style(theme, style, document.pi_tone_at(at), !matched || selected);
            if let Some(role) = highlights.role_at(start + offset) {
                style = match role {
                    syntax::Role::Emphasis => style.add_modifier(Modifier::ITALIC),
                    syntax::Role::Strong => style.add_modifier(Modifier::BOLD),
                    syntax::Role::Todo if !matched || selected => style
                        .fg(theme.syntax.literal.into())
                        .add_modifier(Modifier::BOLD),
                    _ if matched && !selected => style,
                    _ => theme
                        .syntax
                        .color(role)
                        .map_or(style, |color| style.fg(color.into())),
                };
                if matches!(role, syntax::Role::Module | syntax::Role::Conditional) {
                    style = style.add_modifier(Modifier::ITALIC);
                }
            }
            if document
                .rich_span_at(at)
                .is_some_and(|span| matches!(span.part, crate::document::RichPart::Image(_)))
            {
                style = style.bold();
                if !matched || selected {
                    style = style.fg(theme.syntax.operator.into());
                }
            }
            if misspelled && !underlined && !selected && !matched {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            if underlined {
                style = style
                    .add_modifier(Modifier::UNDERLINED)
                    .underline_color(underline_color);
            }
            let preview_caret = preview_cursor == Some(start + offset);
            if preview_caret {
                style = style.add_modifier(Modifier::REVERSED);
            }
            if column >= left && column + cells <= left + width {
                let x = x_text + (column - left) as u16;
                // Never emit document control characters as terminal escape sequences.
                if g == "\t" {
                    buffer.set_stringn(x, y, " ".repeat(cells), cells, style);
                } else if g.chars().any(char::is_control) {
                    buffer.set_stringn(x, y, "�", cells, style);
                } else {
                    buffer.set_stringn(x, y, glyph, cells, style);
                }
            }
            if (selected || matched || paired || preview_caret || underlined)
                && column + cells > left
                && column < left + width
            {
                // set_stringn resets wide-grapheme continuation cells; restore
                // their background so the complete grapheme stays highlighted.
                let visible_start = column.max(left);
                let visible_end = (column + cells).min(left + width);
                buffer.set_style(
                    Rect::new(
                        x_text + (visible_start - left) as u16,
                        y,
                        (visible_end - visible_start) as u16,
                        1,
                    ),
                    style,
                );
            }
            column += cells;
        }
        if last_segment && column >= left && column < left + width {
            let end = document.line_end(line);
            let selected = if selected_line {
                // Linewise Visual shows one cell for an empty line, but no
                // end-of-line placeholder or padding after a nonempty line.
                line_start == end
            } else {
                selection_range.as_ref().is_some_and(|range| {
                    range.contains(&end) || (range.is_empty() && range.start == line_start)
                })
            };
            let matched = line < document.line_count()
                && search_hits(end, document.line_start(line + 1).max(end + 1));
            let preview_caret = preview_cursor == Some(end);
            let yanked =
                line_start == end && yank.is_some_and(|shape| shape.covers_empty_line(line, end));
            if selected || yanked || matched || preview_caret {
                let mut style = if selected {
                    selection_style
                } else if yanked {
                    Style::default().bg(theme.picker_selection.into())
                } else if matched {
                    search_style
                } else {
                    Style::default()
                };
                if preview_caret {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                buffer.set_stringn(x_text + (column - left) as u16, y, " ", 1, style);
            }
        }
        if last_segment
            && column + 2 < left + width
            && let Some(mark) = explorer_row.and_then(|row| row.git)
        {
            let (badge, color) = explorer_git_mark(mark, theme);
            buffer.set_stringn(
                x_text + width as u16 - 2,
                y,
                badge,
                1,
                Style::default().fg(color.into()),
            );
        }
        if last_segment && column < left + width {
            virtual_text::paint(
                buffer,
                Rect::new(x_text, y, width as u16, 1),
                column,
                left,
                document
                    .virtual_text(line)
                    .iter()
                    .chain(document.diagnostic_virtual_text(line)),
                theme,
            );
        }
        // Explorer indentation belongs to the tree, not the source-code guides.
        // Overlay only blank cells to preserve selection and combining marks.
        if continuation || explorer.is_some() {
            continue;
        }
        let guide_end = (depth / unit * unit).min(left + width);
        for col in (left.div_ceil(unit) * unit..guide_end).step_by(unit) {
            let cell = &mut buffer[(x_text + (col - left) as u16, y)];
            if cell.symbol() == " " {
                let active = active_guide
                    .as_ref()
                    .is_some_and(|(column, rows)| *column == col && rows.contains(&line));
                cell.set_symbol("▎").set_fg(if active {
                    active_guide_color
                } else {
                    guide_color
                });
            }
        }
    }
}

/// Read every event so ignored terminal responses cannot accumulate indefinitely.
pub fn read_event(reader: &EventReader) -> io::Result<Event> {
    reader.read(|_| true)
}
pub fn poll_event(reader: &EventReader, timeout: std::time::Duration) -> io::Result<bool> {
    reader.poll(Some(timeout), |_| true)
}

// Re-export only for the executable's event transport, not for the editing core.
pub use termina::Event as TerminalEvent;
