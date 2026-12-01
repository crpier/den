//! Bounded preview frames. Media is decoded on the document-open worker.
use std::{
    fs::File,
    io::{Cursor, Read},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::Duration,
};

use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, Limits, RgbImage, codecs::gif::GifDecoder,
};

use super::picture::{MAX_PREVIEW_SIDE, encode};

const MAX_GIF_FRAMES: usize = 160;
const MAX_GIF_PIXELS: u64 = 32 * 1024 * 1024;
const MIN_DELAY_MS: u64 = 80;
pub(super) const VIDEO_WIDTH: u32 = 256;
pub(super) const VIDEO_HEIGHT: u32 = 144;
const MAX_FRAME_PNG_BYTES: usize = 96 * 1024;
const VIDEO_FRAME_BYTES: usize = VIDEO_WIDTH as usize * VIDEO_HEIGHT as usize * 3;
const MAX_VIDEO_FRAMES: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Animation {
    frames: Vec<(Duration, Arc<[u8]>)>,
    bytes: usize,
    duration: Duration,
}

impl Animation {
    fn new() -> Self {
        Self {
            frames: Vec::new(),
            bytes: 0,
            duration: Duration::ZERO,
        }
    }

    fn push(&mut self, frame: Arc<[u8]>, delay: Duration) {
        self.duration += delay;
        self.bytes += frame.len();
        self.frames.push((self.duration, frame));
    }

    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn frame_at(&self, elapsed: Duration) -> (&Arc<[u8]>, Duration) {
        let time = Duration::from_nanos((elapsed.as_nanos() % self.duration.as_nanos()) as u64);
        let (end, frame) = &self.frames[self.frames.partition_point(|(end, _)| *end <= time)];
        (frame, *end - time)
    }
}

pub(super) fn gif(source: &[u8], limits: Limits, budget: usize) -> Option<Animation> {
    if budget == 0 {
        return None;
    }
    let mut decoder = GifDecoder::new(Cursor::new(source)).ok()?;
    decoder.set_limits(limits).ok()?;
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    let mut animation = Animation::new();
    for (index, frame) in decoder.into_frames().enumerate() {
        if index == MAX_GIF_FRAMES || pixels.saturating_mul(index as u64 + 1) > MAX_GIF_PIXELS {
            return None;
        }
        let frame = frame.ok()?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let delay = u64::from(numer)
            .div_ceil(u64::from(denom))
            .max(MIN_DELAY_MS);
        let image = DynamicImage::ImageRgba8(frame.into_buffer());
        let preview = if width.max(height) > MAX_PREVIEW_SIDE {
            image.thumbnail(MAX_PREVIEW_SIDE, MAX_PREVIEW_SIDE)
        } else {
            image
        };
        animation.push(
            encode(
                &preview,
                (budget - animation.bytes).min(MAX_FRAME_PNG_BYTES),
            )?,
            Duration::from_millis(delay),
        );
    }
    (animation.frames.len() > 1).then_some(animation)
}

/// Feed ffmpeg an already opened regular file as seekable stdin (`fd:`).
/// Do not pass an untrusted path, enable remote protocols, or decode audio.
pub(super) fn video(file: File, budget: usize) -> Option<Animation> {
    if budget == 0 {
        return None;
    }
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin", "-v", "error", "-max_alloc", "67108864",
            "-protocol_whitelist", "fd,pipe", "-threads", "1", "-f", "mov",
            "-enable_drefs", "0", "-i", "fd:", "-map", "0:v:0", "-an", "-sn", "-dn",
            "-filter_threads", "1", "-vf", "fps=10,scale=256:144:force_original_aspect_ratio=decrease,pad=256:144:(ow-iw)/2:(oh-ih)/2,setsar=1",
            "-frames:v", "101", "-pix_fmt", "rgb24", "-threads", "1", "-f", "rawvideo", "pipe:1",
        ])
        .stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn().ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(video_frames(stdout, budget));
    });
    let animation = match receive.recv_timeout(Duration::from_secs(3)) {
        Ok(Some(animation)) => animation,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    // EOF on stdout ordinarily accompanies exit; do not allow a decoder
    // that closes its output early to hold the open worker indefinitely.
    let deadline = std::time::Instant::now() + Duration::from_millis(100);
    while std::time::Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return status.success().then_some(animation);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn video_frames(mut input: impl Read, budget: usize) -> Option<Animation> {
    let mut animation = Animation::new();
    loop {
        let mut pixels = vec![0; VIDEO_FRAME_BYTES];
        if input.read(&mut pixels[..1]).ok()? == 0 {
            break;
        }
        if animation.frames.len() == MAX_VIDEO_FRAMES {
            return None;
        }
        input.read_exact(&mut pixels[1..]).ok()?;
        let frame = RgbImage::from_raw(VIDEO_WIDTH, VIDEO_HEIGHT, pixels)?;
        let png = encode(
            &DynamicImage::ImageRgb8(frame),
            (budget - animation.bytes).min(MAX_FRAME_PNG_BYTES),
        )?;
        animation.push(png, Duration::from_millis(100));
    }
    (!animation.frames.is_empty()).then_some(animation)
}
