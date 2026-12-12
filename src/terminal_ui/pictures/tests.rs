use std::{fs, path::PathBuf};

use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};

use super::*;

fn fixture(dir: &std::path::Path) -> PathBuf {
    let mut gif = GifEncoder::new(fs::File::create(dir.join("sample.gif")).unwrap());
    for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
        let pixels = RgbaImage::from_pixel(4, 4, Rgba(color));
        gif.encode_frame(Frame::from_parts(
            pixels,
            0,
            0,
            Delay::from_numer_denom_ms(100, 1),
        ))
        .unwrap();
    }
    let path = dir.join("motion.md");
    fs::write(&path, "![Sample](sample.gif)\n").unwrap();
    path
}

#[test]
fn frame_clock_loops_and_freezes_while_hidden_or_manually_paused() {
    let dir = tempfile::tempdir().unwrap();
    let rendered = crate::document::rendered_markdown::read(fixture(dir.path())).unwrap();
    let picture = rendered.rendered_markdown().unwrap().images[0]
        .picture
        .as_ref()
        .unwrap();
    let clip = picture.animation.as_ref().unwrap();
    let (first, _) = clip.frame_at(Duration::ZERO);
    let (second, _) = clip.frame_at(Duration::from_millis(100));
    assert_ne!(first, second);
    assert_eq!(clip.frame_at(Duration::from_millis(200)).0, first);
    let mut placements = [Placement {
        rect: Rect::default(),
        png: Arc::clone(first),
        motion: Some((Arc::clone(clip), false)),
        background: None,
    }];
    let start = Instant::now();
    let mut playback = Playback::default();
    let at = |ms| start + Duration::from_millis(ms);
    assert_eq!(
        playback.select_frames(&mut placements, at(0)),
        Some(at(100))
    );
    assert_eq!(
        playback.select_frames(&mut placements, at(110)),
        Some(at(200))
    );
    assert_eq!(&placements[0].png, second);
    assert_eq!(playback.select_frames(&mut [], at(125)), None);
    assert_eq!(
        playback.select_frames(&mut placements, at(1_000)),
        Some(at(1_075))
    );
    assert_eq!(&placements[0].png, second);
    placements[0].motion.as_mut().unwrap().1 = true;
    assert_eq!(playback.select_frames(&mut placements, at(1_010)), None);
    assert_eq!(playback.select_frames(&mut [], at(1_015)), None);
    assert_eq!(playback.select_frames(&mut placements, at(5_000)), None);
    assert_eq!(&placements[0].png, second);
    placements[0].motion.as_mut().unwrap().1 = false;
    assert_eq!(
        playback.select_frames(&mut placements, at(5_001)),
        Some(at(5_066))
    );
}
