use den::{
    document::{Document, VirtualTextChunk, VirtualTextStyle},
    editing::Input,
    terminal_ui,
    theme::{Theme, ThemeColor},
    workspace::Workspace,
};
use ratatui::{Terminal, backend::TestBackend, style::Color};
use std::{fs, io, process::Command};

#[test]
fn theme_overrides_inherit_macchiato_and_reach_the_terminal_renderer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("my-theme.json");
    fs::write(
        &path,
        r##"{
      "background": "terminal",
      "foreground": "#112233",
      "selection": "#445566",
      "indent_guide": "#667788",
      "active_indent_guide": "#99AABB",
      "overlay_background": "#123456",
      "overlay_border": "#89ABCD",
      "virtual_text": { "error_foreground": "#ABCDEF" },
      "exploration": { "unexplored_background": "#445566" }
    }"##,
    )
    .unwrap();
    let theme = Theme::load(&path).unwrap();
    assert_eq!(theme.status_background, Theme::MACCHIATO.status_background);
    assert_eq!(theme.background, ThemeColor::Terminal);
    assert_eq!(
        theme.exploration.unexplored_background,
        ThemeColor::Rgb(0x44, 0x55, 0x66)
    );
    assert_eq!(
        theme.exploration.explored_background,
        Theme::MACCHIATO.exploration.explored_background
    );

    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut w = Workspace::new(Document::from_text("abc\n  def"));
    assert!(w.document.set_virtual_text(
        0,
        [(
            0,
            vec![VirtualTextChunk::new("error", VirtualTextStyle::Error)]
        )]
    ));
    w.handle(Input::Char('v'));
    terminal
        .draw(|frame| terminal_ui::render_with_theme(frame, &mut w, &theme))
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(2, 0)].fg, Color::Rgb(0x11, 0x22, 0x33));
    assert_eq!(buffer[(2, 0)].bg, Color::Rgb(0x44, 0x55, 0x66));
    assert_eq!(buffer[(6, 0)].fg, Color::Rgb(0xab, 0xcd, 0xef));
    assert_eq!(
        buffer[(6, 0)].bg,
        Theme::MACCHIATO.virtual_text.error_background.into()
    );
    assert_eq!(buffer[(2, 1)].symbol(), "▎");
    assert_eq!(buffer[(2, 1)].fg, Color::Rgb(0x66, 0x77, 0x88));
    assert_eq!(buffer[(79, 22)].bg, Color::Reset);
    assert_eq!(buffer[(79, 23)].bg, Color::Rgb(0x1e, 0x20, 0x30));

    w.handle(Input::Escape);
    w.handle(Input::Char('j'));
    terminal
        .draw(|frame| terminal_ui::render_with_theme(frame, &mut w, &theme))
        .unwrap();
    assert_eq!(
        terminal.backend().buffer()[(2, 1)].fg,
        Color::Rgb(0x99, 0xaa, 0xbb)
    );

    w.handle(Input::Char(':'));
    terminal
        .draw(|frame| terminal_ui::render_with_theme(frame, &mut w, &theme))
        .unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(14, 4)].fg, Color::Rgb(0x89, 0xab, 0xcd));
    assert_eq!(buffer[(30, 5)].bg, Color::Rgb(0x12, 0x34, 0x56));
}

#[test]
fn malformed_and_oversized_theme_files_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.json");
    for input in [
        r##"{"background":"#abc"}"##,
        r#"{"backgroud":"terminal"}"#,
        "[]",
        "{",
    ] {
        fs::write(&path, input).unwrap();
        assert!(Theme::load(&path).is_err(), "unexpectedly accepted {input}");
    }
    fs::write(&path, vec![b' '; 16 * 1024 + 1]).unwrap();
    assert_eq!(
        Theme::load(&path).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn startup_reports_theme_errors_before_entering_terminal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let config_home = dir.path();
    let den_config = config_home.join("den");
    fs::create_dir(&den_config).unwrap();
    fs::write(den_config.join("theme.json"), r#"{"typo":"terminal"}"#).unwrap();
    let binary = env!("CARGO_BIN_EXE_den");
    let output = Command::new(binary)
        .env("XDG_CONFIG_HOME", config_home)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("theme.json") && error.contains("unknown field `typo`"),
        "{error}"
    );
    assert!(output.stdout.is_empty());

    let missing = config_home.join("explicit.json");
    let output = Command::new(binary)
        .env("XDG_CONFIG_HOME", config_home)
        .arg("--theme")
        .arg(&missing)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("explicit.json"));
    assert!(output.stdout.is_empty());
}
