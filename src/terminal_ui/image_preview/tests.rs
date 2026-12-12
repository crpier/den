use ratatui::{Terminal, backend::TestBackend};

use crate::{
    editing::Input,
    terminal_ui::{FrameDecorations, render_frame_with_decorations},
    workspace::{Effect, Workspace},
};

use super::*;

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    sequence
        .chars()
        .filter_map(|ch| w.handle(Input::Char(ch)))
        .last()
}

fn attach(w: &mut Workspace, cache: &mut Cache, name: &str, size: (u32, u32)) {
    let Some(Effect::AttachImage(request)) = keys(w, " pv") else {
        panic!("expected clipboard image request");
    };
    let image = ImageReference {
        label: format!("[Image: {name}]").into(),
        bytes: name.as_bytes().into(),
        mime_type: "image/png".into(),
        filename: Some(name.into()),
        pixel_size: Some(size),
    };
    assert!(w.finish_pi_image(request.id, Ok(image.clone())));
    // Payload encoding is covered by the image worker's real PNG fixtures.
    cache.remember(
        &image,
        "thumb".as_bytes().into(),
        "full preview".as_bytes().into(),
    );
}

fn draw(
    term: &mut Terminal<TestBackend>,
    w: &mut Workspace,
    cache: Option<&Cache>,
) -> Vec<pictures::Placement> {
    let mut placements = Vec::new();
    w.set_picture_graphics(cache.is_some());
    term.draw(|frame| {
        let theme = &Theme::MACCHIATO;
        render_frame_with_decorations(
            frame,
            w,
            theme,
            None,
            None,
            None,
            FrameDecorations {
                pictures: Some(&mut placements),
                image_graphics: cache.map(|cache| Graphics {
                    cache,
                    cell_aspect: 0.5,
                }),
                active_guide: None,
            },
        );
        pictures::hide_overlays(&mut placements, frame.buffer_mut(), theme.background.into());
    })
    .unwrap();
    placements
}

#[test]
fn thumbnails_precede_draft_follow_order_and_disappear_after_resize() {
    let mut w = Workspace::new(Document::from_pi_draft("draft words\nremain"));
    let mut cache = Cache::default();
    attach(&mut w, &mut cache, "wide.png", (500, 140));
    attach(&mut w, &mut cache, "tall.png", (140, 500));
    let draft = w.document.rich_content();
    let caret = w.view.cursor;
    let mut wide_term = Terminal::new(TestBackend::new(72, 18)).unwrap();
    let wide = draw(&mut wide_term, &mut w, Some(&cache));
    assert_eq!(wide.len(), 2);
    assert!(wide[0].rect.x < wide[1].rect.x);
    assert!(wide[0].rect.width > wide[1].rect.width);
    let position = wide_term.get_cursor_position().unwrap();
    assert!(wide.iter().all(|tile| tile.rect.bottom() <= position.y));
    let buffer = wide_term.backend().buffer();
    assert_eq!(buffer[(0, 0)].symbol(), "1");
    assert_eq!(buffer[(24, 0)].symbol(), "2");
    assert_eq!(buffer[(24, 0)].fg, Theme::MACCHIATO.picker_accent.into());
    assert_eq!(buffer[position].symbol(), "[");
    assert_eq!(buffer[position].fg, Theme::MACCHIATO.syntax.operator.into());

    let mut narrow_term = Terminal::new(TestBackend::new(11, 5)).unwrap();
    let narrow = draw(&mut narrow_term, &mut w, Some(&cache));
    assert!(narrow.is_empty());
    let pos = narrow_term.get_cursor_position().unwrap();
    assert_eq!(narrow_term.backend().buffer()[pos].symbol(), "[");
    assert_eq!(w.view.cursor, caret);
    assert_eq!(w.document.rich_content(), draft);
    assert!(draw(&mut wide_term, &mut w, None).is_empty());
}

#[test]
fn preview_replaces_thumbnail_placements_and_escape_restores_the_caret() {
    let mut w = Workspace::new(Document::from_pi_draft("draft words"));
    let mut cache = Cache::default();
    attach(&mut w, &mut cache, "wide.png", (700, 400));
    attach(&mut w, &mut cache, "tall.png", (400, 700));
    let caret = w.view.cursor;
    let mut terminal = Terminal::new(TestBackend::new(72, 24)).unwrap();
    let mut active = Vec::new();
    let thumbnails = draw(&mut terminal, &mut w, Some(&cache));
    let thumb_height = thumbnails[1].rect.height;
    let mut wire = Vec::new();
    pictures::update(&mut wire, &mut active, thumbnails).unwrap();
    assert_eq!(active.len(), 2);
    w.handle(Input::Char('K'));
    let preview = draw(&mut terminal, &mut w, Some(&cache));
    assert_eq!(preview.len(), 1);
    assert!(preview[0].rect.height > thumb_height);
    wire.clear();
    pictures::update(&mut wire, &mut active, preview).unwrap();
    let wire = String::from_utf8_lossy(&wire);
    assert_eq!(wire.matches("a=d,d=I").count(), 2);
    assert_eq!(wire.matches("a=T,f=100").count(), 1);
    w.handle(Input::Escape);
    assert_eq!(w.view.cursor, caret);
    assert_eq!(draw(&mut terminal, &mut w, Some(&cache)).len(), 2);
    assert!(w.pi_image_preview().is_none());
}

#[test]
fn a_command_prompt_hides_the_thumbnail_it_covers_until_dismissed() {
    let mut w = Workspace::new(Document::from_pi_draft("draft words"));
    let mut cache = Cache::default();
    attach(&mut w, &mut cache, "wide.png", (700, 400));
    let mut terminal = Terminal::new(TestBackend::new(52, 16)).unwrap();
    let thumbnails = draw(&mut terminal, &mut w, Some(&cache));
    assert_eq!(thumbnails.len(), 1);
    w.handle(Input::Char(':'));
    assert!(draw(&mut terminal, &mut w, Some(&cache)).is_empty());
    w.handle(Input::Control('c'));
    let restored = draw(&mut terminal, &mut w, Some(&cache));
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].rect, thumbnails[0].rect);
}

#[test]
fn aspect_fit_uses_terminal_pixels_and_stays_within_the_reserved_rect() {
    let area = Rect::new(2, 4, 20, 10);
    assert_eq!(fit(area, (20, 20), 0.5), area);
    assert_eq!(fit(area, (10, 20), 0.5), Rect::new(7, 4, 10, 10));
    assert_eq!(fit(area, (80, 20), 0.5), Rect::new(2, 7, 20, 3));
    assert_eq!(fit(area, (1, 2000), 0.5).width, 1);
    assert!(fit(Rect::default(), (10, 10), 0.5).is_empty());
    assert_eq!(fit(area, (20, 20), 1.0), Rect::new(7, 4, 10, 10));
}
