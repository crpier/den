//! Decode local images on the existing document-open worker, never in paint.
use std::{
    fs::File,
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use image::{ImageEncoder, ImageFormat, ImageReader, Limits, codecs::png::PngEncoder};
use rustix::fs::{Mode, OFlags};
use url::Url;

pub(super) const MAX_IMAGES: usize = 16;
pub(super) const TOTAL_PNG_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
pub(super) const MAX_PREVIEW_SIDE: u32 = 384;
const MAX_VIDEO_BYTES: u64 = 32 * 1024 * 1024;

use super::motion::{self, Animation};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    clipboard_png: Result<Arc<[u8]>, CopyLimit>,
    pub(crate) preview: Arc<[u8]>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) animation: Option<Arc<Animation>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyLimit {
    Image,
    Render,
}

impl Picture {
    pub(crate) fn clipboard_png(&self) -> Result<Arc<[u8]>, &'static str> {
        self.clipboard_png
            .as_ref()
            .map(Arc::clone)
            .map_err(|limit| match limit {
                CopyLimit::Image => "Full-resolution PNG exceeds the 4 MiB image limit",
                CopyLimit::Render => "Full-resolution PNG does not fit the 8 MiB render budget",
            })
    }

    pub(super) fn bytes(&self) -> usize {
        let preview_bytes = self
            .animation
            .as_ref()
            .map_or(self.preview.len(), |motion| {
                let first = motion.frame_at(std::time::Duration::ZERO).0;
                motion.bytes()
                    + if Arc::ptr_eq(first, &self.preview) {
                        0
                    } else {
                        self.preview.len()
                    }
            });
        preview_bytes
            + self
                .clipboard_png
                .as_ref()
                .ok()
                .filter(|png| !Arc::ptr_eq(png, &self.preview))
                .map_or(0, |png| png.len())
    }
}

pub(super) fn local_media(document: &Path, reference: &str, video: bool) -> Option<PathBuf> {
    // A relative file URI decodes escaped path characters without ever
    // opening URLs, shares, devices, or paths containing terminal controls.
    if reference.is_empty()
        || reference.starts_with("//")
        || reference.contains([':', '\\'])
        || reference.chars().any(char::is_control)
    {
        return None;
    }
    let local = Url::from_file_path(document).ok()?.join(reference).ok()?;
    if local.host().is_some() || local.query().is_some() || local.fragment().is_some() {
        return None;
    }
    let path = local.to_file_path().ok()?;
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" if !video => Some(path),
        "mp4" | "mov" | "m4v" if video => Some(path),
        _ => None,
    }
}

fn regular_file(path: &Path, limit: u64) -> Option<File> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .ok()?;
    let file = File::from(fd);
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= limit).then_some(file)
}

pub(super) fn load_video(path: &Path, remaining: usize) -> Option<Picture> {
    let animation = motion::video(regular_file(path, MAX_VIDEO_BYTES)?, remaining)?;
    let preview = Arc::clone(animation.frame_at(std::time::Duration::ZERO).0);
    Some(Picture {
        preview,
        clipboard_png: Err(CopyLimit::Image),
        width: motion::VIDEO_WIDTH,
        height: motion::VIDEO_HEIGHT,
        animation: Some(Arc::new(animation)),
    })
}

pub(super) fn load(path: &Path, remaining: usize, animate: bool) -> Option<Picture> {
    if remaining == 0 {
        return None;
    }
    let file = regular_file(path, MAX_FILE_BYTES as u64)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif
    ) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits.clone());
    let mut bitmap = reader.decode().ok()?;
    // Keep decoded pixels in a bounded format. A photo can still have a
    // preview even when its full-resolution PNG exceeds the clipboard cap.
    if bitmap.color().bytes_per_pixel() > 4 {
        bitmap = bitmap.into_rgba8().into();
    }
    let (width, height) = (bitmap.width(), bitmap.height());
    let (preview, clipboard_png) = if width.max(height) <= MAX_PREVIEW_SIDE {
        let preview = encode(&bitmap, remaining.min(MAX_PNG_BYTES))?;
        (Arc::clone(&preview), Ok(preview))
    } else {
        let preview = encode(
            &bitmap.thumbnail(MAX_PREVIEW_SIDE, MAX_PREVIEW_SIDE),
            remaining,
        )?;
        let clipboard_png = encode(&bitmap, MAX_PNG_BYTES)
            .ok_or(CopyLimit::Image)
            .and_then(|png| {
                if png.len() <= remaining - preview.len() {
                    Ok(png)
                } else {
                    Err(CopyLimit::Render)
                }
            });
        (preview, clipboard_png)
    };
    let mut picture = Picture {
        clipboard_png,
        preview,
        width,
        height,
        animation: None,
    };
    if animate && format == ImageFormat::Gif {
        picture.animation = motion::gif(&bytes, limits, remaining - picture.bytes()).map(Arc::new);
    }
    Some(picture)
}

pub(super) fn encode(bitmap: &image::DynamicImage, limit: usize) -> Option<Arc<[u8]>> {
    let mut png = CappedPng {
        bytes: Vec::new(),
        limit,
    };
    PngEncoder::new(&mut png)
        .write_image(
            bitmap.as_bytes(),
            bitmap.width(),
            bitmap.height(),
            bitmap.color().into(),
        )
        .ok()?;
    Some(Arc::from(png.bytes))
}

struct CappedPng {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for CappedPng {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("PNG exceeds its byte limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
