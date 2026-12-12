use std::fs;

use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder, codecs::png::PngEncoder};

use super::*;

fn fixture(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
    let pixels = RgbImage::from_pixel(width, height, Rgb([211, 31, 102]));
    let mut bytes = Vec::new();
    match format {
        ImageFormat::Png => PngEncoder::new(&mut bytes)
            .write_image(&pixels, width, height, image::ExtendedColorType::Rgb8)
            .unwrap(),
        ImageFormat::Jpeg => JpegEncoder::new(&mut bytes)
            .write_image(&pixels, width, height, image::ExtendedColorType::Rgb8)
            .unwrap(),
        _ => unreachable!("only enable the formats this loader can read"),
    }
    bytes
}

#[test]
fn png_and_jpeg_snapshots_preserve_originals_and_produce_two_bounded_pngs() {
    for (format, mime) in [
        (ImageFormat::Png, "image/png"),
        (ImageFormat::Jpeg, "image/jpeg"),
    ] {
        let bytes = fixture(1024, 512, format);
        let snapshot = snapshot(bytes.clone(), None).unwrap();
        assert_eq!(snapshot.image.bytes.as_ref(), bytes);
        assert_eq!(snapshot.image.mime_type.as_ref(), mime);
        assert_eq!(snapshot.image.pixel_size, Some((1024, 512)));
        assert!(snapshot.image.label.contains("Clipboard"));
        let thumb =
            image::load_from_memory_with_format(&snapshot.thumbnail, ImageFormat::Png).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (160, 80));
        let preview =
            image::load_from_memory_with_format(&snapshot.preview, ImageFormat::Png).unwrap();
        assert_eq!((preview.width(), preview.height()), (768, 384));
    }
}

#[test]
fn files_are_snapshotted_by_content_and_labels_do_not_expose_path_or_controls() {
    let temp = tempfile::tempdir().unwrap();
    let filename = "screenshot\x1b.bmp"; // conflicting extension is not a format hint
    let file = temp.path().join(filename);
    let bytes = fixture(100, 40, ImageFormat::Png);
    fs::write(&file, &bytes).unwrap();
    let snapshot = load_file(&file).unwrap();
    fs::write(&file, b"changed later").unwrap();
    assert_eq!(snapshot.image.bytes.as_ref(), bytes);
    assert_eq!(snapshot.image.mime_type.as_ref(), "image/png");
    assert_eq!(snapshot.image.filename.as_deref(), Some("screenshot�.bmp"));
    assert!(snapshot.image.label.contains("screenshot�.bmp"));
    assert!(!snapshot.image.label.chars().any(char::is_control));
    assert!(!snapshot.image.label.contains(temp.path().to_str().unwrap()));
}

#[test]
fn unsafe_or_invalid_file_snapshots_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("large.png");
    let large = File::create(&file).unwrap();
    large.set_len(MAX_BYTES as u64 + 1).unwrap();
    assert!(
        load_file(&file)
            .err()
            .unwrap()
            .to_string()
            .contains("8 MiB")
    );
    assert!(load_file(temp.path()).is_err());
    #[cfg(unix)]
    {
        let link = temp.path().join("symlink.png");
        let regular = temp.path().join("valid.png");
        fs::write(&regular, fixture(100, 40, ImageFormat::Png)).unwrap();
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        assert!(load_file(&link).is_err());
    }
    assert!(snapshot(b"not an image".to_vec(), None).is_err());
    assert!(snapshot(fixture(MAX_SIDE + 1, 1, ImageFormat::Png), None).is_err());
    let mut truncated = fixture(100, 40, ImageFormat::Png);
    truncated.truncate(30);
    assert!(snapshot(truncated, None).is_err());
}
