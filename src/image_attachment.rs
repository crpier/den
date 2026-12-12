//! Read one explicit image source, validate it, and snapshot it off the UI thread.
use std::{
    fs::File,
    io::{self, Cursor, Read},
    path::Path,
    sync::Arc,
};

use den::{document::ImageReference, workspace::ImageSource};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits};
use rustix::fs::{Mode, OFlags};

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 4096;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_THUMB_SIDE: u32 = 160;
const MAX_PREVIEW_SIDE: u32 = 768;

pub(crate) struct LoadedImage {
    pub(crate) image: ImageReference,
    pub(crate) thumbnail: Arc<[u8]>,
    pub(crate) preview: Arc<[u8]>,
}

pub(crate) async fn load(source: ImageSource) -> io::Result<LoadedImage> {
    match source {
        ImageSource::Clipboard => {
            let bytes = crate::clipboard::paste_image(MAX_BYTES).await?;
            tokio::task::spawn_blocking(move || snapshot(bytes, None))
        }
        ImageSource::File(path) => tokio::task::spawn_blocking(move || load_file(&path)),
    }
    .await
    .map_err(io::Error::other)?
}

fn load_file(path: &Path) -> io::Result<LoadedImage> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("choose a regular image file"));
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err(io::Error::other("image exceeds 8 MiB"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let filename = path
        .file_name()
        .map(|name| display_name(&name.to_string_lossy()));
    snapshot(bytes, filename)
}

fn display_name(name: &str) -> Arc<str> {
    let mut chars = name.chars().map(|ch| {
        if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            '�'
        } else {
            ch
        }
    });
    let mut name: String = chars.by_ref().take(48).collect();
    if chars.next().is_some() {
        name.push('…');
    }
    name.into()
}

fn snapshot(bytes: Vec<u8>, filename: Option<Arc<str>>) -> io::Result<LoadedImage> {
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("image exceeds 8 MiB"));
    }
    let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let mime_type = match reader.format() {
        Some(ImageFormat::Png) => "image/png",
        Some(ImageFormat::Jpeg) => "image/jpeg",
        _ => return Err(io::Error::other("expected a PNG or JPEG image")),
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let decode_error = |error| io::Error::other(format!("cannot decode image: {error}"));
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    if width == 0
        || height == 0
        || width.max(height) > MAX_SIDE
        || decoder.total_bytes() > MAX_DECODE_BYTES
    {
        return Err(io::Error::other("decoded image exceeds the size limit"));
    }
    let orientation = decoder.orientation().map_err(decode_error)?;
    let mut bitmap = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    bitmap.apply_orientation(orientation);
    // Round-trip the original PNG/JPEG to Pi, not one of the downsized previews.
    let thumb = preview_png(&bitmap, MAX_THUMB_SIDE)?;
    let preview = if bitmap.width().max(bitmap.height()) <= MAX_THUMB_SIDE {
        thumb.clone()
    } else {
        preview_png(&bitmap, MAX_PREVIEW_SIDE)?
    };
    let name = filename.as_deref().unwrap_or("Clipboard");
    let size = if bytes.len() < 1024 {
        format!("{} B", bytes.len())
    } else {
        format!("{} KiB", bytes.len().div_ceil(1024))
    };
    let image = ImageReference {
        label: format!("[Image: {name} · {size}]").into(),
        bytes: bytes.into(),
        mime_type: mime_type.into(),
        filename,
        pixel_size: Some((bitmap.width(), bitmap.height())),
    };
    Ok(LoadedImage {
        image,
        thumbnail: thumb,
        preview,
    })
}

fn preview_png(bitmap: &DynamicImage, max_side: u32) -> io::Result<Arc<[u8]>> {
    let pixels = if bitmap.width().max(bitmap.height()) <= max_side {
        bitmap.to_rgba8()
    } else {
        bitmap.thumbnail(max_side, max_side).into_rgba8()
    };
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            &pixels,
            pixels.width(),
            pixels.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(io::Error::other)?;
    Ok(png.into())
}

#[cfg(test)]
mod tests;
