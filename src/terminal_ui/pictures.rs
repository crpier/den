//! Inline Kitty graphics for the terminal frontend. Core navigation uses the
//! reserved rows even though visual payloads are written outside Ratatui.
use std::{
    io::{self, Write},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use ratatui::{buffer::Buffer, layout::Rect, style::Color};

use crate::{
    document::{Document, rendered_markdown::motion::Animation},
    workspace::Viewport,
};

#[cfg(test)]
mod tests;

const FIRST_ID: u32 = 0x4445_0001;
const MAX_PLACEMENTS: usize = 32;

pub(super) struct Placement {
    pub(super) rect: Rect,
    png: Arc<[u8]>,
    motion: Option<(Arc<Animation>, bool)>,
    background: Option<Color>,
}

/// Static images use the same placement and overlay lifetime as rendered media.
pub(super) fn place_png(
    target: &mut Vec<Placement>,
    rect: Rect,
    png: &Arc<[u8]>,
    background: Option<Color>,
) {
    if !rect.is_empty() && target.len() < MAX_PLACEMENTS {
        target.push(Placement {
            rect,
            png: png.clone(),
            motion: None,
            background,
        });
    }
}

#[derive(Default)]
pub(super) struct Playback {
    clocks: Vec<Clock>,
}

struct Clock {
    clip: Weak<Animation>,
    elapsed: Duration,
    since: Option<Instant>,
    visible: bool,
}

impl Clock {
    fn set_playing(&mut self, now: Instant, playing: bool) {
        if playing {
            self.since.get_or_insert(now);
        } else if let Some(start) = self.since.take() {
            self.elapsed += now.saturating_duration_since(start);
        }
    }

    fn elapsed_at(&self, now: Instant) -> Duration {
        self.elapsed
            + self
                .since
                .map_or(Duration::ZERO, |start| now.saturating_duration_since(start))
    }
}

impl Playback {
    pub(super) fn select_frames(
        &mut self,
        placements: &mut [Placement],
        now: Instant,
    ) -> Option<Instant> {
        self.clocks.retain(|clock| clock.clip.strong_count() > 0);
        for clock in &mut self.clocks {
            clock.visible = false;
        }
        let mut deadline = None;
        for placement in placements {
            let Some((clip, paused)) = &placement.motion else {
                continue;
            };
            let weak = Arc::downgrade(clip);
            let index = self
                .clocks
                .iter()
                .position(|clock| clock.clip.ptr_eq(&weak))
                .unwrap_or_else(|| {
                    self.clocks.push(Clock {
                        clip: weak,
                        elapsed: Duration::ZERO,
                        since: None,
                        visible: false,
                    });
                    self.clocks.len() - 1
                });
            let clock = &mut self.clocks[index];
            clock.visible = true;
            clock.set_playing(now, !paused);
            let (png, remaining) = clip.frame_at(clock.elapsed_at(now));
            placement.png = Arc::clone(png);
            if !paused {
                let next = now + remaining;
                deadline = Some(deadline.map_or(next, |old: Instant| old.min(next)));
            }
        }
        for clock in &mut self.clocks {
            if !clock.visible {
                clock.set_playing(now, false);
            }
        }
        deadline
    }
}

pub(super) fn supported() -> bool {
    std::env::var_os("TMUX").is_none()
        && std::env::var_os("STY").is_none()
        && (std::env::var("TERM_PROGRAM").as_deref() == Ok("ghostty")
            || matches!(
                std::env::var("TERM").as_deref(),
                Ok("xterm-kitty" | "xterm-ghostty")
            ))
}

pub(super) fn collect(
    target: &mut Vec<Placement>,
    area: Rect,
    document: &Document,
    viewport: &Viewport,
) {
    let (Some(rendered), Some(layout)) = (document.rendered_markdown(), &viewport.wrapped) else {
        return;
    };
    for (row, line) in layout
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.start.picture_row == 1)
    {
        if target.len() == MAX_PLACEMENTS {
            break;
        }
        let Some(image) = rendered.image_at_row(document.line_start(line.start.line)) else {
            continue;
        };
        let Some(picture) = &image.picture else {
            continue;
        };
        // Place only complete rectangles. The ALT label remains available when
        // scrolling clips the rectangle or the terminal cannot place images.
        let rows = layout.rows[row..]
            .iter()
            .take_while(|r| r.start.line == line.start.line && r.start.picture_row != 0)
            .count();
        if rows != usize::from(viewport.picture_rows()) {
            continue;
        }
        let available = area.width.saturating_sub(viewport.gutter);
        // Approximately 1:2 cells. Kitty preserves the image aspect ratio.
        let columns = (2 * rows as u32 * picture.width)
            .div_ceil(picture.height)
            .clamp(1, u32::from(available)) as u16;
        let fitted_rows = ((u32::from(columns) * picture.height).div_ceil(2 * picture.width)
            as u16)
            .clamp(1, rows as u16);
        target.push(Placement {
            rect: Rect::new(
                area.x + viewport.gutter,
                area.y + row as u16,
                columns,
                fitted_rows,
            ),
            png: Arc::clone(&picture.preview),
            background: None,
            motion: picture
                .animation
                .as_ref()
                .map(|clip| (Arc::clone(clip), image.paused)),
        });
    }
}

pub(super) fn hide_under(placements: &mut Vec<Placement>, overlay: Rect) {
    placements.retain(|placement| placement.rect.intersection(overlay).is_empty());
}

pub(super) fn hide_overlays(placements: &mut Vec<Placement>, buffer: &Buffer, background: Color) {
    placements.retain(|placement| {
        let background = placement.background.unwrap_or(background);
        placement.rect.positions().all(|at| {
            buffer
                .cell(at)
                .is_some_and(|cell| cell.symbol() == " " && cell.bg == background)
        })
    });
}

pub(super) fn clear(output: &mut impl Write, count: usize) -> io::Result<()> {
    for index in 0..count {
        delete(output, index)?;
    }
    Ok(())
}

fn delete(output: &mut impl Write, index: usize) -> io::Result<()> {
    write!(
        output,
        "\x1b_Ga=d,d=I,i={},q=2\x1b\\",
        FIRST_ID + index as u32
    )
}

pub(super) fn update(
    output: &mut impl Write,
    old: &mut Vec<Placement>,
    new: Vec<Placement>,
) -> io::Result<()> {
    let changed = |index: usize, placement: &Placement| {
        old.get(index)
            .is_none_or(|old| old.rect != placement.rect || !Arc::ptr_eq(&old.png, &placement.png))
    };
    let mut updates = new
        .iter()
        .enumerate()
        .filter(|(index, placement)| changed(*index, placement))
        .peekable();
    for index in new.len()..old.len() {
        delete(output, index)?;
    }
    if updates.peek().is_some() {
        output.write_all(b"\x1b7")?;
        for (index, placement) in updates {
            if index < old.len() {
                delete(output, index)?;
            }
            let rect = placement.rect;
            write!(output, "\x1b[{};{}H", rect.y + 1, rect.x + 1)?;
            let mut chunks = placement.png.chunks(3 * 1024).peekable();
            if let Some(data) = chunks.next() {
                write!(
                    output,
                    "\x1b_Ga=T,f=100,C=1,q=2,i={},c={},r={},m={};{}\x1b\\",
                    FIRST_ID + index as u32,
                    rect.width,
                    rect.height,
                    u8::from(chunks.peek().is_some()),
                    Base64Display::new(data, &STANDARD)
                )?;
            }
            while let Some(data) = chunks.next() {
                write!(
                    output,
                    "\x1b_Gm={};{}\x1b\\",
                    u8::from(chunks.peek().is_some()),
                    Base64Display::new(data, &STANDARD)
                )?;
            }
        }
        output.write_all(b"\x1b8")?;
    }
    *old = new;
    output.flush()
}
