use den::{
    document::Document,
    editing::{Input, Mode},
    terminal_ui::{self, FrontendEvent},
    theme::Theme,
    workspace::{Effect, SearchWorker, Workspace},
};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
    layout::Position,
    style::Color,
};
use ratatui_termina::termina::{
    Event,
    event::{KeyCode, KeyEvent, KeyEventKind, Modifiers},
};

#[test]
fn rejected_comment_keeps_the_escape_hint_after_the_toast_is_gone() {
    let mut w = Workspace::new(Document::from_text("unchanged"));
    let mut terminal = Terminal::new(TestBackend::new(64, 8)).unwrap();
    for key in "gcOddQ".chars() {
        w.handle(Input::Char(key));
    }
    w.message.clear();
    draw_document(&mut terminal, &mut w);
    let status = |terminal: &Terminal<TestBackend>| {
        let buffer = terminal.backend().buffer();
        (0..64).map(|x| buffer[(x, 7)].symbol()).collect::<String>()
    };
    assert!(status(&terminal).contains("Can't comment here · Esc to resume"));
    assert_eq!(w.document.line(0), "unchanged");
    assert!(!w.should_quit);
    w.handle(Input::Escape);
    draw_document(&mut terminal, &mut w);
    assert!(status(&terminal).contains("NORMAL"));
}

#[test]
fn command_suggestions_paint_below_the_prompt_and_scroll_to_the_selection() {
    use den::theme::Theme;
    use ratatui::style::Color;

    let mut w = Workspace::new(Document::from_text("underlying"));
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    for text in ["gitdiff --here", "gitdiff --unified"] {
        w.handle(Input::Char(':'));
        w.handle(Input::Paste(text.into()));
        w.handle(Input::Enter);
    }
    w.handle(Input::Char(':'));
    w.handle(Input::Down);
    draw_document(&mut terminal, &mut w);
    let buffer = terminal.backend().buffer();
    let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!(row(3).contains("│:"));
    assert!(row(3).contains(":gitdiff --unified"));
    assert!(row(2).contains("Esc restore · Tab keep · Enter runs input"));
    assert!(row(4).contains(":gitdiff --unified"));
    assert!(row(5).contains(":gitdiff --here"));
    assert_eq!(
        buffer[(17, 4)].bg,
        Color::from(Theme::default().picker_selection)
    );

    w.handle(Input::Up);
    draw_document(&mut terminal, &mut w);
    assert_eq!(
        terminal.backend().buffer()[(17, 5)].bg,
        Color::from(Theme::default().picker_selection)
    );
    w.handle(Input::Down);
    draw_document(&mut terminal, &mut w);
    assert_eq!(
        terminal.backend().buffer()[(17, 4)].bg,
        Color::from(Theme::default().picker_selection)
    );

    let mut tiny = Terminal::new(TestBackend::new(3, 3)).unwrap();
    draw_document(&mut tiny, &mut w);
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiff --unified");
    w.handle(Input::Escape);
    assert_eq!(w.prompt().unwrap().text, "");
}

#[test]
fn mixed_command_suggestions_label_history_and_built_ins_without_copying_labels() {
    let mut w = Workspace::new(Document::from_text("underlying"));
    w.restore_command_history(vec!["gitdiff --unified".into(), "gitdiffall".into()]);
    w.handle(Input::Char(':'));
    w.handle(Input::Paste("gitdiff".into()));
    w.handle(Input::Down);
    w.handle(Input::Down);
    w.handle(Input::Down);

    for (width, history, built_in) in [(80, "History", "Built-in"), (20, "H", "B")] {
        let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
        draw_document(&mut terminal, &mut w);
        let buffer = terminal.backend().buffer();
        let row = |y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        assert!(row(4).contains(&format!("{history}│")));
        assert!(row(5).contains(&format!("{history}│"))); // Deduplicated built-in stays history.
        assert!(row(6).contains(&format!("{built_in}│")));
        if width == 80 {
            assert!(row(5).contains(":gitdiffall"));
            assert!(row(6).contains(":gitdiffrefresh"));
        }
    }
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiffrefresh");
}

#[test]
fn scratch_write_prompt_shows_the_destination_and_labels_path_rows() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = Workspace::new(Document::from_text("notes"));
    w.handle(Input::Control('s'));
    assert_eq!(w.prompt().unwrap().text, "w ");
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        w.prompt_suggestions().unwrap().path_directory(),
        Some(cwd.as_path())
    );
    let path = dir.path().join("notes file.txt");
    std::fs::write(&path, "existing").unwrap();
    w.handle(Input::Paste(format!("{}/no", dir.path().display())));
    let request = w.next_prompt_path_completion().unwrap();
    w.finish_completion(request.run());
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    draw_document(&mut terminal, &mut w);
    let buffer = terminal.backend().buffer();
    let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!(row(4).contains("Path│"));
    assert!(row(5).contains(dir.path().file_name().unwrap().to_str().unwrap()));
    w.handle(Input::Down);
    assert_eq!(w.prompt().unwrap().text, format!("w {}", path.display()));
    w.handle(Input::Control('c'));
    assert!(w.prompt().is_none());
    assert_eq!(w.document.snapshot().to_string(), "notes");
}

#[test]
fn automatic_command_completion_requires_a_visible_row() {
    let mut w = Workspace::new(Document::from_text("underlying"));
    w.handle(Input::Char(':'));
    w.handle(Input::Paste("pipr".into()));
    let mut tiny = Terminal::new(TestBackend::new(3, 3)).unwrap();
    draw_document(&mut tiny, &mut w);
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.prompt().unwrap().text, "pipr");
    let mut normal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    draw_document(&mut normal, &mut w);
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.prompt().unwrap().text, "piprompt");
}

#[test]
fn command_feedback_remains_visible_when_the_prompt_blocks_top_toasts() {
    let mut w = Workspace::new(Document::from_text("underlying"));
    w.handle(Input::Char(':'));
    w.handle(Input::Paste("gitdiff --unifeid".into()));
    w.handle(Input::Enter);
    for (width, height) in [(80, 20), (42, 12), (42, 5)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        draw_document(&mut terminal, &mut w);
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains(":gitdiff --unifeid"));
        assert!(
            screen.contains("Unknown Git diff"),
            "missing feedback at {width}×{height}: {screen}"
        );
    }
}

#[test]
fn rejected_replace_feedback_is_visible_when_the_caret_blocks_both_toasts() {
    let mut w = Workspace::new(Document::from_text(&format!(
        "first\n{}\nlast",
        "a".repeat(30)
    )));
    for c in "j$4r".chars() {
        w.handle(Input::Char(c));
    }
    let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
    draw_document(&mut terminal, &mut w);
    let status = |terminal: &Terminal<TestBackend>| {
        (0..60)
            .map(|x| terminal.backend().buffer()[(x, 17)].symbol())
            .collect::<String>()
    };
    assert!(status(&terminal).contains("NORMAL · replace"));
    w.handle(Input::Char('x'));
    draw_document(&mut terminal, &mut w);
    assert!(status(&terminal).contains("Not enough graphemes"));
    assert!(!w.document.is_dirty());
}

#[test]
fn command_history_elision_keeps_distinct_path_suffixes_and_copies_full_text() {
    let mut w = Workspace::new(Document::from_text("underlying"));
    let shared = "nested/".repeat(12);
    let latest = format!("e {shared}second-file.txt");
    for text in [format!("e {shared}first-file.txt"), latest.clone()] {
        w.handle(Input::Char(':'));
        w.handle(Input::Paste(text));
        w.handle(Input::Enter);
    }
    w.handle(Input::Char(':'));
    w.handle(Input::Down);
    let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
    draw_document(&mut terminal, &mut w);
    let buffer = terminal.backend().buffer();
    let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!(row(4).contains('…') && row(4).contains("second-file.txt"));
    assert!(row(5).contains('…') && row(5).contains("first-file.txt"));
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, latest);
}

#[test]
fn surround_previews_its_target_with_visual_style_until_the_delimiter() {
    use den::theme::Theme;
    use ratatui::style::{Color, Modifier};

    let source = "  alpha beta\r\nnext\r\n";
    let mut w = Workspace::new(Document::from_text(source));
    let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    let color = Color::from(Theme::default().selection);
    let send = |w: &mut Workspace, keys: &str| {
        for c in keys.chars() {
            w.handle(Input::Char(c));
        }
    };
    let selected = |terminal: &Terminal<TestBackend>| {
        let buffer = terminal.backend().buffer();
        (0..40)
            .filter(|&x| {
                let cell = &buffer[(x, 0)];
                cell.bg == color && cell.modifier.contains(Modifier::BOLD)
            })
            .collect::<Vec<_>>()
    };
    send(&mut w, "^ys");
    let cursor = w.view.cursor;
    let revision = w.document.revision();
    draw_document(&mut terminal, &mut w);
    assert!(selected(&terminal).is_empty());
    send(&mut w, "$");
    draw_document(&mut terminal, &mut w);
    assert_eq!(selected(&terminal), (4..14).collect::<Vec<_>>());
    assert_eq!(w.view.cursor, cursor);
    assert_eq!(w.document.revision(), revision);
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.view.selection.is_none());
    w.handle(Input::Escape);
    draw_document(&mut terminal, &mut w);
    assert!(selected(&terminal).is_empty());

    send(&mut w, "ysiw");
    draw_document(&mut terminal, &mut w);
    assert_eq!(selected(&terminal), (4..9).collect::<Vec<_>>());
    send(&mut w, "x"); // Invalid delimiter clears the preview and leaves text alone.
    draw_document(&mut terminal, &mut w);
    assert!(selected(&terminal).is_empty());
    assert_eq!(w.document.snapshot().to_string(), source);

    send(&mut w, "yss");
    draw_document(&mut terminal, &mut w);
    assert_eq!(selected(&terminal), (4..14).collect::<Vec<_>>());
    let buffer = terminal.backend().buffer();
    let status: String = (0..buffer.area.width)
        .map(|x| buffer[(x, buffer.area.height - 1)].symbol())
        .collect();
    assert!(status.contains("NORMAL · delimiter"));
    send(&mut w, ")");
    draw_document(&mut terminal, &mut w);
    assert!(selected(&terminal).is_empty());
    assert_eq!(
        w.document.snapshot().to_string(),
        "  (alpha beta)\r\nnext\r\n"
    );
    send(&mut w, "u2yss");
    draw_document(&mut terminal, &mut w);
    assert_eq!(terminal.backend().buffer()[(2, 1)].bg, color);
    assert_ne!(terminal.backend().buffer()[(6, 1)].bg, color);
    // An origin change invalidates both painting and delimiter acceptance.
    w.view.cursor = w.document.line_start(1);
    draw_document(&mut terminal, &mut w);
    assert!(selected(&terminal).is_empty());
    send(&mut w, "]");
    assert_eq!(w.document.snapshot().to_string(), source);
}

#[test]
fn ordinary_yanks_pulse_only_over_the_copied_text_and_expire() {
    use den::theme::Theme;
    use ratatui::style::Color;
    use std::time::{Duration, Instant};

    let mut w = Workspace::new(Document::from_text("abc def\nxyz end\n"));
    let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    let color = Color::from(Theme::default().picker_selection);
    let marked = |term: &Terminal<TestBackend>, x, y| term.backend().buffer()[(x, y)].bg == color;
    let revision = w.document.revision();
    w.handle(Input::Control('v'));
    for c in "jly".chars() {
        w.handle(Input::Char(c));
    }
    draw_document(&mut terminal, &mut w);
    for y in 0..2 {
        assert!(marked(&terminal, 2, y));
        assert!(marked(&terminal, 3, y));
        assert!(!marked(&terminal, 4, y));
    }
    assert_eq!(w.document.revision(), revision);
    assert!(w.message.is_empty());
    w.expire_yank(Instant::now() + Duration::from_secs(1));
    draw_document(&mut terminal, &mut w);
    assert!(!marked(&terminal, 2, 0));

    for c in "yy".chars() {
        w.handle(Input::Char(c));
    }
    draw_document(&mut terminal, &mut w);
    assert!(marked(&terminal, 8, 0));
    assert!(!marked(&terminal, 9, 0));
    w.handle(Input::Char('x'));
    draw_document(&mut terminal, &mut w);
    assert!(!marked(&terminal, 2, 0)); // Do not paint stale ranges after editing.
    w.expire_yank(Instant::now() + Duration::from_secs(1));
    for c in "\"_yy".chars() {
        w.handle(Input::Char(c));
    }
    assert!(w.yank_deadline().is_none());
    for c in " yy".chars() {
        w.handle(Input::Char(c));
    }
    assert!(w.yank_deadline().is_none()); // Wait for a successful send.
    w.finish_clipboard(Ok(None));
    draw_document(&mut terminal, &mut w);
    assert!(marked(&terminal, 2, 0));
    w.expire_yank(Instant::now() + Duration::from_secs(1));
    for c in "\"+yy".chars() {
        w.handle(Input::Char(c));
    }
    w.finish_clipboard(Err(std::io::Error::other("write failed")));
    assert!(w.yank_deadline().is_none());
}

#[test]
fn empty_startup_hint_is_presentation_only_and_retires_on_input() {
    let mut w = Workspace::new(Document::from_text(""));
    let mut terminal = Terminal::new(TestBackend::new(54, 8)).unwrap();
    let mut screen = |w: &mut Workspace| -> String {
        let frame = draw_document(&mut terminal, w);
        frame
            .buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    };
    assert!(screen(&mut w).contains("sk  Find a shortcut"));
    assert!(w.document.is_empty());
    assert!(!w.document.is_dirty());
    w.handle(Input::Char('i'));
    assert!(!screen(&mut w).contains("Find a shortcut"));
    w.handle(Input::Escape);
    assert!(!screen(&mut w).contains("Find a shortcut"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.txt");
    std::fs::write(&path, "").unwrap();
    assert!(!screen(&mut Workspace::open(&path).unwrap()).contains("Find a shortcut"));
}

#[test]
fn messages_recall_a_missing_tool_remedy_after_coaching_without_retrying() {
    let mut w = Workspace::new(Document::from_text("abcd"));
    w.message = den::workspace::tool_start_error("ty", None, std::io::ErrorKind::NotFound.into())
        .to_string();
    assert!(w.take_feedback().contains(":health ty"));
    for c in "lhx".chars() {
        w.handle(Input::Char(c));
    }
    assert!(w.take_shortcut_tip().is_some());
    let command = |w: &mut Workspace, text: &str| {
        w.handle(Input::Char(':'));
        w.handle(Input::Paste(text.into()));
        w.handle(Input::Enter)
    };
    assert!(command(&mut w, "messages").is_none());
    let mut term = Terminal::new(TestBackend::new(52, 8)).unwrap();
    let frame = draw_document(&mut term, &mut w);
    let text: String = frame
        .buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("MESSAGES"));
    assert!(text.contains("ty not found on PATH; :health ty"));
    assert!(text.contains("local words"));
    assert!(!text.contains("Tip:"));
    w.handle(Input::Char('x'));
    w.handle(Input::Char('q'));
    assert_eq!(w.document.line(0), "bcd");
    let Some(Effect::ToolHealth {
        tool: Some(tool), ..
    }) = command(&mut w, "health ty")
    else {
        panic!("expected targeted health request")
    };
    assert_eq!(tool, "ty");
}

#[test]
fn tool_health_is_read_only_and_ignores_results_from_closed_reports() {
    let mut w = Workspace::new(Document::from_text("keep me"));
    let mut terminal = Terminal::new(TestBackend::new(45, 10)).unwrap();
    let open = |w: &mut Workspace| {
        for c in ":health".chars() {
            w.handle(Input::Char(c));
        }
        let Some(Effect::ToolHealth { id, tool: None }) = w.handle(Input::Enter) else {
            panic!("expected health effect")
        };
        id
    };
    let first = open(&mut w);
    w.handle(Input::Escape);
    let second = open(&mut w);
    w.finish_health(first, vec!["old result".into()]);
    w.finish_health(
        second,
        vec!["current result".into(), "x".repeat(45) + ":e PATH"],
    );
    w.finish_health(first, vec!["old result".into()]);
    w.handle(Input::Char('x'));
    draw_document(&mut terminal, &mut w);
    let buffer = terminal.backend().buffer();
    let row = |y| (0..45).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!(row(0).contains("current result"));
    assert!(
        row(2).contains(":e PATH"),
        "health recovery wraps rather than clipping"
    );
    assert!(row(9).contains("HEALTH"));
    w.handle(Input::Char('q'));
    w.finish_health(second, vec!["late result".into()]);
    draw_document(&mut terminal, &mut w);
    assert_eq!(w.document.snapshot().to_string(), "keep me");
    assert_eq!(w.view.cursor, 0);
    assert!(!terminal.backend().buffer()[(1, 9)].symbol().contains('H'));
}

#[test]
fn eol_virtual_text_matches_neovim_spacing_colors_and_narrow_clipping() {
    use den::document::{VirtualTextChunk as Chunk, VirtualTextStyle as V};
    use den::theme::Theme;
    use ratatui::style::Modifier;

    let text = "let café = 42;\r\n界x\r\n\r\n01234567890123456789";
    let mut w = Workspace::new(Document::from_text(text));
    assert!(w.document.set_virtual_text(
        0,
        [
            (
                0,
                vec![
                    Chunk::new("  ", V::Plain),
                    Chunk::new("■", V::Hint),
                    Chunk::new("■ unused variable: café", V::Warn)
                ]
            ),
            (1, vec![Chunk::new("01234567890123456789界", V::Error)]),
            (2, vec![Chunk::new("\t\u{1b}note", V::Info)]),
        ]
    ));
    let mut terminal = Terminal::new(TestBackend::new(27, 8)).unwrap();
    let draw = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace| {
        terminal
            .draw(|f| terminal_ui::render(f, w))
            .unwrap()
            .buffer
            .clone()
    };
    let buffer = draw(&mut terminal, &mut w);
    let row = |buffer: &ratatui::buffer::Buffer, y| {
        (0..27).map(|x| buffer[(x, y)].symbol()).collect::<String>()
    };
    // Recorded in Neovim 0.12 with `virtual_text.spacing=2`, nowrap and Macchiato.
    assert_eq!(row(&buffer, 0), "1 let café = 42;   ■■ unuse");
    let colors = Theme::MACCHIATO.virtual_text;
    assert_eq!(buffer[(18, 0)].bg, Theme::MACCHIATO.background.into());
    assert_eq!(buffer[(19, 0)].fg, colors.hint_foreground.into());
    assert_eq!(buffer[(19, 0)].bg, colors.hint_background.into());
    assert_eq!(buffer[(20, 0)].fg, colors.warn_foreground.into());
    assert_eq!(buffer[(26, 0)].bg, colors.warn_background.into());
    assert!(buffer[(20, 0)].modifier.contains(Modifier::ITALIC));
    assert_eq!(
        buffer[(26, 1)].symbol(),
        " ",
        "half a wide grapheme is not drawn"
    );
    assert_eq!(buffer[(26, 1)].bg, colors.error_background.into());
    assert!(row(&buffer, 2).starts_with("2   ^[note"));

    w.handle(Input::Char('A'));
    let buffer = draw(&mut terminal, &mut w);
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    assert_eq!(cursor, Position::new(16, 0));
    assert_eq!(buffer[(cursor.x, cursor.y)].symbol(), " ");
    assert_eq!(w.document.snapshot().to_string(), text);
    assert!(!w.document.is_dirty());
    w.handle(Input::Escape);
    for key in "G$".chars() {
        w.handle(Input::Char(key));
    }
    w.view.left_column = 17;
    let buffer = draw(&mut terminal, &mut w);
    assert!(
        row(&buffer, 0).starts_with("3    ■■ unused variable:"),
        "when EOL is offscreen to the left, anchor at the first visible cell"
    );
}

#[test]
fn virtual_text_is_shared_in_splits_but_never_becomes_document_content() {
    use den::document::{VirtualTextChunk as Chunk, VirtualTextStyle as V};

    let mut w = Workspace::new(Document::from_text("alpha\nbeta"));
    let annotation = || [(0, vec![Chunk::new("NOTE", V::Info)])];
    assert!(w.document.set_virtual_text(0, annotation()));
    w.handle(Input::Control('w'));
    w.handle(Input::Char('v'));
    let mut terminal = Terminal::new(TestBackend::new(62, 8)).unwrap();
    let mut count = |w: &mut Workspace| {
        let frame = terminal.draw(|f| terminal_ui::render(f, w)).unwrap();
        let row: String = (0..62).map(|x| frame.buffer[(x, 0)].symbol()).collect();
        row.matches("NOTE").count()
    };
    assert_eq!(count(&mut w), 2);
    assert!(!w.document.is_dirty());
    assert_eq!(w.document.history_len(), 1);
    w.handle(Input::Char('x'));
    assert_eq!(count(&mut w), 0);
    assert!(!w.document.set_virtual_text(0, annotation()));
    w.handle(Input::Char('u'));
    assert_eq!(w.document.snapshot().to_string(), "alpha\nbeta");
    assert_eq!(count(&mut w), 0);
    let revision = w.document.revision();
    assert!(w.document.set_virtual_text(revision, annotation()));
    assert_eq!(count(&mut w), 2);
    assert!(w.document.set_virtual_text(revision, []));
    assert_eq!(count(&mut w), 0);
}

#[test]
fn caret_highlights_only_its_bracket_pair_and_clears_when_it_moves_away() {
    use den::theme::Theme;
    use ratatui::style::{Color, Modifier};

    let mut w = Workspace::new(Document::from_text("(界[β]\r\n  (x)\r\n)"));
    let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
    let frame = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace| {
        terminal
            .draw(|f| terminal_ui::render(f, w))
            .unwrap()
            .buffer
            .clone()
    };
    let color = Color::from(Theme::default().bracket_match);
    let assert_pair = |buffer: &ratatui::buffer::Buffer, positions: &[(u16, u16)]| {
        for y in 0..3 {
            for x in 0..12 {
                let cell = &buffer[(x, y)];
                if positions.contains(&(x, y)) {
                    assert_eq!(cell.bg, color, "({x}, {y})");
                    assert!(cell.modifier.contains(Modifier::BOLD));
                } else {
                    assert_ne!(cell.bg, color, "({x}, {y})");
                }
            }
        }
    };
    assert_pair(&frame(&mut terminal, &mut w), &[(2, 0), (2, 2)]);
    w.handle(Input::Char('l'));
    assert_pair(&frame(&mut terminal, &mut w), &[]); // Does not look ahead like `%`.
    w.handle(Input::Char('l'));
    assert_pair(&frame(&mut terminal, &mut w), &[(5, 0), (7, 0)]);
    w.handle(Input::Char('G'));
    assert_pair(&frame(&mut terminal, &mut w), &[(2, 0), (2, 2)]);
    w.handle(Input::Char('A'));
    assert_pair(&frame(&mut terminal, &mut w), &[(2, 0), (2, 2)]);
    w.handle(Input::Char('z'));
    assert_pair(&frame(&mut terminal, &mut w), &[]);
}

#[test]
fn unmatched_and_offscreen_brackets_do_not_get_highlighted() {
    use den::theme::Theme;
    use ratatui::style::Color;
    let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
    for text in ["[one", "{one\ntwo\nthree\n}"] {
        let mut w = Workspace::new(Document::from_text(text));
        let buffer = terminal
            .draw(|f| terminal_ui::render(f, &mut w))
            .unwrap()
            .buffer
            .clone();
        assert_ne!(
            buffer[(2, 0)].bg,
            Color::from(Theme::default().bracket_match)
        );
    }
}

#[test]
fn file_search_paints_full_matches_and_normal_escape_clears_them() {
    use den::theme::Theme;
    use ratatui::style::Color;

    let mut w = Workspace::new(Document::from_text("a界\r\nb e\u{301}z"));
    let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
    w.handle(Input::Char('/'));
    w.handle(Input::Control('t'));
    w.handle(Input::Control('t'));
    w.handle(Input::Paste("界\\R[b]|\\p{M}".into()));
    let Some(Effect::Search(request)) = w.handle(Input::Enter) else {
        panic!("expected search")
    };
    w.finish_search(SearchWorker::default().run(request));
    let search_color = Color::from(Theme::default().search_match);
    let selected_color = Color::from(Theme::default().selection);
    let frame = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace| {
        terminal
            .draw(|f| terminal_ui::render(f, w))
            .unwrap()
            .buffer
            .clone()
    };
    let buffer = frame(&mut terminal, &mut w);
    for at in [(3, 0), (4, 0), (5, 0), (2, 1), (4, 1)] {
        assert_eq!(buffer[at].bg, search_color, "{at:?}");
    }
    assert_ne!(buffer[(5, 1)].bg, search_color);
    w.handle(Input::Char('v'));
    assert_eq!(frame(&mut terminal, &mut w)[(3, 0)].bg, selected_color);
    w.handle(Input::Escape);
    assert_eq!(frame(&mut terminal, &mut w)[(3, 0)].bg, search_color);
    w.handle(Input::Escape);
    assert_ne!(frame(&mut terminal, &mut w)[(3, 0)].bg, search_color);
    w.handle(Input::Char('n'));
    assert_eq!(frame(&mut terminal, &mut w)[(3, 0)].bg, search_color);
}

#[test]
fn rendering_scrolls_to_unicode_cursor_and_handles_small_sizes() {
    for (width, height) in [(1, 1), (2, 2), (20, 6), (80, 24)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut w = Workspace::new(Document::from_text("a\t界👩‍💻\ne\u{301}\nthird\nfourth\n"));
        w.handle(Input::Char('G'));
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        w.handle(Input::Char('g'));
        w.handle(Input::Char('g'));
        w.handle(Input::Char('$'));
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        if width == 80 {
            let row: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .take(width as usize)
                .map(|c| c.symbol())
                .collect();
            assert!(row.contains('界'));
            assert!(row.contains("👩‍💻"));
        }
    }
}

#[test]
fn wide_grapheme_is_visible_under_cursor_at_right_edge() {
    for grapheme in ["界", "👩‍💻"] {
        let mut terminal = Terminal::new(TestBackend::new(12, 8)).unwrap();
        let mut w = Workspace::new(Document::from_text(&format!("123456789{grapheme}x\n")));
        draw_document(&mut terminal, &mut w);
        w.handle(Input::Char('9'));
        w.handle(Input::Char('l'));
        draw_document(&mut terminal, &mut w);
        let caret = terminal.backend_mut().get_cursor_position().unwrap();
        assert_eq!(w.cursor_column(), 9);
        assert_eq!(caret, Position::new(10, 0));
        assert_eq!(
            terminal.backend().buffer()[(caret.x, caret.y)].symbol(),
            grapheme
        );

        // A pane with only one text cell must still keep the caret visible.
        terminal.backend_mut().resize(3, 8);
        draw_document(&mut terminal, &mut w);
        assert_eq!(
            terminal.backend_mut().get_cursor_position().unwrap(),
            Position::new(2, 0)
        );
        assert_eq!(w.cursor_column(), 9);
    }
}

#[test]
fn search_shifts_the_overlay_to_keep_the_hit_visible_without_resizing_the_pane() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let text = format!("origin\n\n\n\n\n{:<23}hit\n{}", "", "line\n".repeat(17));
    let mut w = Workspace::new(Document::from_text(&text));
    let panes = w.layout_panes(80, 23);
    for c in ":e café".chars() {
        w.handle(Input::Char(c));
    }
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(14, 4)].symbol(), "┌");
    assert_eq!(buffer[(65, 6)].symbol(), "┘");
    assert_eq!(
        (15..22)
            .map(|x| buffer[(x, 5)].symbol())
            .collect::<String>(),
        ":e café"
    );
    assert_eq!(buffer[(1, 23)].symbol(), "C");
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(22, 5)
    );
    assert_eq!(w.layout_panes(80, 23), panes);

    w.handle(Input::Escape);
    assert_eq!(w.prompt().unwrap().mode, Mode::Normal);
    w.handle(Input::Escape);
    assert!(w.prompt().is_none());
    for prefix in ['/', '?'] {
        w.handle(Input::Char(prefix));
        let Some(Effect::Search(request)) = w.handle(Input::Paste("hit".into())) else {
            panic!("expected live search request");
        };
        w.finish_search(SearchWorker::default().run(request));
        assert_eq!(w.cursor_line(), 5);
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(14, 6)].symbol(), "┌");
        assert_eq!(buffer[(65, 8)].symbol(), "┘");
        assert_eq!(buffer[(15, 7)].symbol(), prefix.to_string());
        assert_eq!(
            buffer[(26, 5)].symbol(),
            "h",
            "preview target remains visible"
        );
        assert_eq!(buffer[(1, 23)].symbol(), "S");
        assert_eq!(
            terminal.backend_mut().get_cursor_position().unwrap(),
            Position::new(19, 7)
        );
        assert_eq!(w.layout_panes(80, 23), panes);
        w.handle(Input::Escape);
        assert_eq!(w.prompt().unwrap().mode, Mode::Normal);
        w.handle(Input::Escape);
        assert!(w.prompt().is_none());
        assert_eq!((w.view.cursor, w.view.top_line), (0, 0));
    }
}

#[test]
fn search_overlay_does_not_cover_a_hit_starting_left_of_its_border() {
    let needle = "NEEDLE-TAIL-LONG";
    let text = format!(
        "origin\nline\nline\nabc def gh {needle}\n{}",
        "line\n".repeat(12)
    );
    let mut w = Workspace::new(Document::from_text(&text));
    let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    w.handle(Input::Char('/'));
    let Some(Effect::Search(request)) = w.handle(Input::Paste(needle.into())) else {
        panic!("expected preview");
    };
    w.finish_search(SearchWorker::default().run(request));
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let buf = terminal.backend().buffer();
    let row: String = (0..80).map(|x| buf[(x, 3)].symbol()).collect();
    assert!(row.contains(needle), "{row}");
}

#[test]
fn status_file_path_follows_the_effective_project_without_rewriting_the_buffer_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let source = root.join("src");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    let path = source.join("example.rs");
    std::fs::write(&path, "fn main() {}\n").unwrap();
    let path = path.canonicalize().unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let width = u16::try_from(2 * path.as_os_str().len() + 48)
        .unwrap()
        .max(120);
    let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
    let status = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace| -> String {
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        (0..width)
            .map(|x| terminal.backend().buffer()[(x, 9)].symbol())
            .collect()
    };
    assert!(status(&mut terminal, &mut w).starts_with(" NORMAL  src/example.rs "));
    let project = |w: &mut Workspace, command: String| {
        w.handle(Input::Char(':'));
        w.handle(Input::Paste(command));
        assert!(w.handle(Input::Enter).is_none());
    };
    project(&mut w, format!("project {}", source.display()));
    assert!(status(&mut terminal, &mut w).starts_with(&format!(
        " NORMAL  [pin: {}] example.rs ",
        source.canonicalize().unwrap().display()
    )));
    let outside = dir.path().join("project-other");
    std::fs::create_dir(&outside).unwrap();
    project(&mut w, format!("project {}", outside.display()));
    let outside_label = std::env::var_os("HOME")
        .and_then(|home| path.strip_prefix(home).ok())
        .map_or_else(
            || path.clone(),
            |relative| std::path::Path::new("~").join(relative),
        );
    assert!(status(&mut terminal, &mut w).starts_with(&format!(
        " NORMAL  [pin: {}] {} ",
        outside.canonicalize().unwrap().display(),
        outside_label.display()
    )));
    project(&mut w, "project!".into());
    assert!(status(&mut terminal, &mut w).starts_with(" NORMAL  src/example.rs "));
    assert_eq!(w.document.path(), Some(path.as_path()));
}

#[test]
fn narrow_status_keeps_the_project_pin_and_dirty_file_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir
        .path()
        .join("project-directories".repeat(3))
        .join("manual");
    let work = dir.path().join("document-directories".repeat(3));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let path = work.join("draft.md");
    std::fs::write(&path, "draft\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.handle(Input::Char(':'));
    w.handle(Input::Paste(format!("project {}", root.display())));
    assert!(w.handle(Input::Enter).is_none());
    w.handle(Input::Char('x'));

    for width in [64, 40] {
        let mut terminal = Terminal::new(TestBackend::new(width, 14)).unwrap();
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let status: String = (0..width)
            .map(|x| terminal.backend().buffer()[(x, 13)].symbol())
            .collect();
        assert!(status.starts_with(" NORMAL  [pin: …"), "{status}");
        assert!(status.contains("manual] draft.md [+]"), "{status}");
        assert!(status.ends_with(" 1:1"), "{status}");
    }
}

#[test]
fn pending_keys_use_the_status_slot_before_coordinates_until_completion_or_cancel() {
    let mut w = Workspace::new(Document::from_text("alpha beta gamma delta"));
    let mut terminal = Terminal::new(TestBackend::new(72, 10)).unwrap();
    let row = |w: &mut Workspace, terminal: &mut Terminal<TestBackend>| -> String {
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, 9)].symbol())
            .collect()
    };
    for (key, suffix) in [
        ('2', "2 1:1"),
        ('d', "2d 1:1"),
        ('3', "2d3 1:1"),
        ('i', "2d3i 1:1"),
    ] {
        w.handle(Input::Char(key));
        assert!(row(&mut w, &mut terminal).ends_with(suffix));
        assert_eq!(w.document.line(0), "alpha beta gamma delta");
    }
    terminal.backend_mut().resize(7, 10);
    assert_eq!(row(&mut w, &mut terminal), "d3i 1:1");
    w.handle(Input::Escape);
    assert_eq!(row(&mut w, &mut terminal), " NO 1:1");

    terminal.backend_mut().resize(72, 10);
    w.handle(Input::Char('['));
    assert!(row(&mut w, &mut terminal).ends_with("[ 1:1"));
    w.handle(Input::Control('c'));
    assert!(row(&mut w, &mut terminal).ends_with("  1:1"));
    for key in ['2', 'd', 'w'] {
        w.handle(Input::Char(key));
    }
    assert_eq!(w.document.line(0), "gamma delta");
    assert!(row(&mut w, &mut terminal).ends_with("  1:1"));
}

#[test]
fn pending_keys_follow_the_active_prompt_editor() {
    let mut w = Workspace::new(Document::from_text("document"));
    let mut terminal = Terminal::new(TestBackend::new(72, 10)).unwrap();
    let status = |w: &mut Workspace, terminal: &mut Terminal<TestBackend>| -> String {
        terminal
            .draw(|frame| terminal_ui::render(frame, w))
            .unwrap();
        (0..72)
            .map(|x| terminal.backend().buffer()[(x, 9)].symbol())
            .collect()
    };
    w.handle(Input::Char(':'));
    w.handle(Input::Paste("split".into()));
    assert!(status(&mut w, &mut terminal).ends_with("  1:1"));
    w.handle(Input::Escape);
    w.handle(Input::Char('2'));
    w.handle(Input::Char('d'));
    assert!(status(&mut w, &mut terminal).ends_with("2d 1:1"));
    assert_eq!(w.prompt().unwrap().text, "split");
    w.handle(Input::Control('c'));
    assert!(status(&mut w, &mut terminal).ends_with("  1:1"));
    assert_eq!(w.document.line(0), "document");
}

#[test]
fn rename_prompt_status_shows_its_own_mode_and_drops_the_prefix_when_narrow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.rs");
    std::fs::write(&path, "fn example() {}\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    for key in "wgrn".chars() {
        w.handle(Input::Char(key));
    }

    let mut wide = Terminal::new(TestBackend::new(80, 14)).unwrap();
    let mut narrow = Terminal::new(TestBackend::new(17, 14)).unwrap();
    let status = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace, width| {
        let frame = draw_document(terminal, w);
        (0..width)
            .map(|x| frame.buffer[(x, 13)].symbol())
            .collect::<String>()
    };
    for mode in ["INSERT", "NORMAL"] {
        let wide_status = status(&mut wide, &mut w, 80);
        assert!(
            wide_status.starts_with(&format!(" RENAME · {mode}")),
            "{wide_status}"
        );
        let narrow_status = status(&mut narrow, &mut w, 17);
        assert!(
            narrow_status.starts_with(&format!(" {mode}")),
            "{narrow_status}"
        );
        assert!(!narrow_status.contains('·'), "{narrow_status}");
        w.handle(Input::Escape);
    }
    assert!(status(&mut wide, &mut w, 80).starts_with(" NORMAL "));
}

#[test]
fn keymaps_own_mode_and_pending_keys_until_local_search_is_restored() {
    let source = "origin\ntarget alpha\ntarget beta";
    let mut w = Workspace::new(Document::from_text(source));
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let mut worker = SearchWorker::default();
    let mut send = |w: &mut Workspace, input| {
        let mut effect = w.handle(input);
        while let Some(next) = effect {
            effect = match next {
                Effect::Search(request) => {
                    assert!(w.finish_search(worker.run(request)).is_none());
                    None
                }
                Effect::Picker(request) => w.finish_picker(request.run()),
                _ => panic!("expected only search or picker work"),
            };
        }
    };
    let mut status = |w: &mut Workspace| -> String {
        let frame = draw_document(&mut terminal, w);
        (0..100).map(|x| frame.buffer[(x, 23)].symbol()).collect()
    };

    send(&mut w, Input::Char('/'));
    send(&mut w, Input::Paste("target alpha".into()));
    assert!(status(&mut w).starts_with(" SEARCH · INSERT"));
    send(&mut w, Input::Escape);
    send(&mut w, Input::Char('s'));
    let search = status(&mut w);
    assert!(search.starts_with(" SEARCH · NORMAL"), "{search}");
    assert!(search.ends_with(" s 2:1"), "{search}");

    send(&mut w, Input::Char('k'));
    let help = status(&mut w);
    assert!(help.starts_with(" INSERT"), "{help}");
    assert!(help.ends_with("  2:1"), "{help}");
    send(&mut w, Input::Paste("Down Arrow".into()));
    assert_eq!(w.picker().unwrap().query(), "Down Arrow");
    assert_eq!(w.prompt().unwrap().text, "target alpha");
    for key in [Input::Escape, Input::Char('d')] {
        send(&mut w, key);
    }
    let help = status(&mut w);
    assert!(help.starts_with(" NORMAL"), "{help}");
    assert!(help.ends_with(" d 2:1"), "{help}");

    send(&mut w, Input::Control('c'));
    assert!(w.picker().is_none());
    let restored = status(&mut w);
    assert!(restored.starts_with(" SEARCH · NORMAL"), "{restored}");
    assert!(restored.ends_with("  2:1"), "{restored}");
    for key in ['c', 'i'] {
        send(&mut w, Input::Char(key));
    }
    let editing = status(&mut w);
    assert!(editing.ends_with(" ci 2:1"), "{editing}");
    send(&mut w, Input::Char('w'));
    send(&mut w, Input::Paste("beta".into()));
    assert_eq!(w.prompt().unwrap().text, "target beta");
    assert!(status(&mut w).starts_with(" SEARCH · INSERT"));

    send(&mut w, Input::Enter);
    assert!(w.prompt().is_none());
    let editor = status(&mut w);
    assert!(editor.starts_with(" NORMAL  [No Name]"), "{editor}");
    assert!(editor.ends_with("  3:1"), "{editor}");
    assert_eq!(w.document.snapshot().to_string(), source);
}

#[test]
fn status_coordinates_stay_at_the_edge_when_the_left_side_no_longer_fits() {
    let mut w = Workspace::new(Document::from_text("one\n0123456789012345"));
    for input in ['G', '$', 'i', 'x'] {
        w.handle(Input::Char(input));
    }
    let mut terminal = Terminal::new(TestBackend::new(72, 10)).unwrap();
    for width in [72, 20, 6, 4, 2] {
        terminal.backend_mut().resize(width, 10);
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let status: String = (0..width).map(|x| buffer[(x, 9)].symbol()).collect();
        assert!(
            status.ends_with(if width == 2 { "17" } else { "2:17" }),
            "{status}"
        );
        if width == 72 {
            assert!(status.contains("INSERT  [No Name] [+]"));
        }
    }
}

#[test]
fn local_search_mode_uses_a_badge_or_compact_status_fallback() {
    use den::theme::Theme;
    use ratatui::style::{Color, Modifier};

    let mut w = Workspace::new(Document::from_text("one two two"));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    w.handle(Input::Char('/'));
    let theme = Theme::default();
    for mode in ["Exact", "Fuzzy", "Regex", "Exact"] {
        let Some(Effect::Search(request)) = w.handle(Input::Paste("two".into())) else {
            panic!("expected live search request");
        };
        w.finish_search(SearchWorker::default().run(request));
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
        let x = row(4)
            .find(mode)
            .map(|byte| row(4)[..byte].chars().count())
            .unwrap() as u16;
        let cell = &buffer[(x, 4)];
        assert_eq!(cell.fg, Color::from(theme.syntax.operator));
        assert_eq!(cell.bg, Color::from(theme.picker_preview_line));
        assert!(cell.modifier.contains(Modifier::ITALIC));
        assert!(row(4).contains("Ctrl-y"));
        assert!(row(4).contains(if mode == "Regex" {
            "match case"
        } else {
            "smart · ignore case"
        }));
        assert!(row(23).starts_with(" SEARCH · INSERT  "));
        assert!(!row(23).contains(mode));
        assert!(row(23).ends_with("1/2  1:5"), "{}", row(23));
        w.handle(Input::Control('u'));
        w.handle(Input::Control('t'));
    }

    // No space for a border: retain the matcher name in the compact status.
    terminal.backend_mut().resize(16, 3);
    w.handle(Input::Paste("two".into()));
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    let mut rows = (0..3).map(|y| {
        (0..16)
            .map(|x| terminal.backend().buffer()[(x, y)].symbol())
            .collect::<String>()
    });
    assert!(rows.next().unwrap().contains("/two"));
    assert!(rows.next_back().unwrap().starts_with("Fuzzy INSERT"));
}

#[test]
fn substitution_review_shows_the_change_and_decisions_before_editing() {
    let mut w = Workspace::new(Document::from_text("cat cat"));
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    w.handle(Input::Char(':'));
    let Some(Effect::Search(scan)) = w.handle(Input::Paste("%s/cat/dog/gc".into())) else {
        panic!("expected preview request");
    };
    w.finish_search(SearchWorker::default().run(scan));
    w.handle(Input::Enter);
    draw_document(&mut terminal, &mut w);
    let buffer = terminal.backend().buffer();
    let row = |y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    assert!((1..23).any(|y| row(y).contains(r#""cat" → "dog""#)));
    assert!(row(23).contains("y replace · n skip · a all"));
    assert!(row(23).contains("1/2"));
    assert!(row(0).contains("cat cat"));
    assert_eq!(
        buffer[(2, 0)].bg,
        Color::from(Theme::MACCHIATO.search_match)
    );
    assert_ne!(
        buffer[(6, 0)].bg,
        Color::from(Theme::MACCHIATO.search_match)
    );
    w.handle(Input::Char('n'));
    draw_document(&mut terminal, &mut w);
    let buffer = terminal.backend().buffer();
    assert_ne!(
        buffer[(2, 0)].bg,
        Color::from(Theme::MACCHIATO.search_match)
    );
    assert_eq!(
        buffer[(6, 0)].bg,
        Color::from(Theme::MACCHIATO.search_match)
    );
    assert_eq!(w.document.snapshot().to_string(), "cat cat");
}

#[test]
fn substitution_projects_changed_text_and_highlights_in_the_focused_pane_only() {
    let source = "Release checklist\n\nTODO review the notes\nTODO test the build\nTODO publish\n";
    for split in [false, true] {
        let mut w = Workspace::new(Document::from_text(source));
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        draw_document(&mut terminal, &mut w);
        if split {
            w.handle(Input::Char(':'));
            w.handle(Input::Paste("vsplit".into()));
            w.handle(Input::Enter);
            w.handle(Input::Control('w'));
            w.handle(Input::Char('h'));
        }
        for key in "3G:".chars() {
            w.handle(Input::Char(key));
        }
        let Some(Effect::Search(scan)) = w.handle(Input::Paste("%s/TODO/DONE/g".into())) else {
            panic!("expected preview request");
        };
        w.finish_search(SearchWorker::default().run(scan));
        let content_row = 2;
        let frame = draw_document(&mut terminal, &mut w);
        let row: String = (0..frame.buffer.area.width)
            .map(|x| frame.buffer[(x, content_row)].symbol())
            .collect();
        assert!(
            row.contains("DONE review the notes"),
            "split={split}: {row:?}"
        );
        assert_eq!(row.contains("TODO review the notes"), split);
        assert_eq!(
            frame.buffer[(2, content_row)].bg,
            Color::from(Theme::MACCHIATO.search_match)
        );
        assert_eq!(w.document.snapshot().to_string(), source);
        assert!(!w.document.is_dirty());

        w.handle(Input::Control('c'));
        let frame = draw_document(&mut terminal, &mut w);
        let row: String = (0..30)
            .map(|x| frame.buffer[(x, content_row)].symbol())
            .collect();
        assert!(row.contains("TODO review the notes"), "{row:?}");
        assert_eq!(w.cursor_line(), 2);
    }
}

#[test]
fn substitution_errors_and_unsupported_reuse_are_visible_without_a_toast() {
    for command in ["%s/foo/bar/gi", "%s//bar/g", "%s/foo/\\1/g", "%s/[/bar/"] {
        let mut w = Workspace::new(Document::from_text("foo foo"));
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        w.handle(Input::Char(':'));
        if let Some(Effect::Search(request)) = w.handle(Input::Paste(command.into())) {
            w.finish_search(SearchWorker::default().run(request));
        }
        w.handle(Input::Enter);
        let frame = draw_document(&mut terminal, &mut w);
        let status: String = (0..80).map(|x| frame.buffer[(x, 9)].symbol()).collect();
        let feedback = match command {
            "%s/foo/bar/gi" => "Unsupported substitute flag",
            "%s//bar/g" => "No previous local search",
            "%s/foo/\\1/g" => "Unsupported substitute replacement escape",
            _ => "Invalid pattern",
        };
        assert!(status.contains(feedback), "{status:?}");
        assert!(w.prompt().is_some());
        assert_eq!(w.document.snapshot().to_string(), "foo foo");
    }
}

#[test]
fn invalid_regex_feedback_remains_in_the_prompt_and_clears_on_correction() {
    let mut w = Workspace::new(Document::from_text("orig\nfoo"));
    let mut terminal = Terminal::new(TestBackend::new(23, 5)).unwrap();
    w.handle(Input::Char('/'));
    for _ in 0..2 {
        w.handle(Input::Control('t'));
    }
    w.handle(Input::Char('['));
    let Some(Effect::Search(request)) = w.handle(Input::Enter) else {
        panic!("expected submission");
    };
    w.finish_search(SearchWorker::default().run(request));
    let status = |terminal: &Terminal<TestBackend>| {
        (0..23)
            .map(|x| terminal.backend().buffer()[(x, 4)].symbol())
            .collect::<String>()
    };
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(status(&terminal).contains("Regex: error @"));
    assert!(status(&terminal).ends_with("1:1"));
    assert_eq!(w.prompt().unwrap().text, "[");
    w.handle(Input::Backspace);
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(!status(&terminal).contains("error"));
    assert_eq!(w.prompt().unwrap().text, "");
    let Some(Effect::Search(request)) = w.handle(Input::Paste("foo".into())) else {
        panic!("expected correction preview");
    };
    w.finish_search(SearchWorker::default().run(request));
    terminal
        .draw(|frame| terminal_ui::render(frame, &mut w))
        .unwrap();
    assert!(status(&terminal).starts_with("Regex INSERT"));
    assert!(status(&terminal).ends_with("1/1  2:1"));
}

#[test]
fn rejected_search_paste_reports_feedback_without_changing_the_draft() {
    let mut w = Workspace::new(Document::from_text("orig\nfoo"));
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    w.handle(Input::Char('/'));
    w.handle(Input::Paste("foo".into()));
    for rejected in ["bar\nother".to_string(), "a".repeat(4094)] {
        w.handle(Input::Paste(rejected));
        assert!(!w.message.is_empty());
        let message = w.message.clone();
        terminal
            .draw(|frame| terminal_ui::render(frame, &mut w))
            .unwrap();
        let buf = terminal.backend().buffer();
        let status: String = (0..100).map(|x| buf[(x, 19)].symbol()).collect();
        assert!(status.contains(&message), "{status}");
        assert_eq!(w.prompt().unwrap().text, "foo");
    }
}

#[test]
fn command_and_search_prompts_share_word_deletion_and_cursor_editing() {
    for prefix in [':', '/', '?'] {
        let mut w = Workspace::new(Document::from_text("file"));
        w.handle(Input::Char(prefix));
        w.handle(Input::Paste("abc 👩‍💻  ".into()));
        w.handle(Input::Control('w'));
        assert_eq!(w.prompt().unwrap().text, "abc ");
        w.handle(Input::Control('a'));
        w.handle(Input::Right);
        w.handle(Input::Delete);
        w.handle(Input::Char('B'));
        assert_eq!(w.prompt().unwrap().text, "aBc ");
        assert_eq!(w.prompt().unwrap().cursor, 2);
        for c in [Input::Control('e'), Input::Backspace] {
            w.handle(c);
        }
        assert_eq!(w.prompt().unwrap().text, "aBc");
        assert_eq!(w.prompt().unwrap().cursor, 3);
        w.handle(Input::Control('u'));
        w.handle(Input::Paste("👩💻".into()));
        w.handle(Input::Left);
        w.handle(Input::Char('\u{200d}'));
        assert_eq!(w.prompt().unwrap().text, "👩‍💻");
        assert_eq!(w.prompt().unwrap().cursor, "👩‍💻".len());
        w.handle(Input::Backspace);
        assert!(w.prompt().unwrap().text.is_empty());
        assert_eq!(w.prompt().unwrap().mode, Mode::Insert);
        w.handle(Input::Paste("no\ncommand".into()));
        assert!(w.prompt().unwrap().text.is_empty());
        w.handle(Input::Control('c'));
        assert!(w.prompt().is_none());
    }
}

#[test]
fn command_overlay_keeps_the_end_of_long_input_visible_on_resize() {
    let mut terminal = Terminal::new(TestBackend::new(10, 8)).unwrap();
    let mut w = Workspace::new(Document::from_text(""));
    for c in ":prefix-abc界e\u{301}".chars() {
        w.handle(Input::Char(c));
    }
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(1, 1)].symbol(), ":");
    assert_eq!(buffer[(5, 1)].symbol(), "界");
    assert_eq!(buffer[(7, 1)].symbol(), "e\u{301}");
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(8, 1)
    );
    for (width, height) in [(1, 1), (2, 2), (4, 4)] {
        terminal.backend_mut().resize(width, height);
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        let cursor = terminal.backend_mut().get_cursor_position().unwrap();
        assert!(cursor.x < width && cursor.y < height);
    }
    assert_eq!(w.prompt().unwrap().text, "prefix-abc界e\u{301}");
    terminal.backend_mut().resize(10, 8);
    w.handle(Input::Control('a'));
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(2, 1)
    );
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "p");
}

#[test]
fn indent_guides_follow_detected_spacing_and_bridge_blank_lines() {
    let text =
        "root\r\n    outer\r\n        inner  gap\r\n\r\n        still\r\n\r\n    outer\r\nroot\r\n";
    let mut w = Workspace::new(Document::from_text(text));
    assert_eq!(w.document.indent_unit(), "    ");
    let mut terminal = Terminal::new(TestBackend::new(25, 13)).unwrap();
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let buffer = terminal.backend().buffer();
    for (y, expected) in [
        (0, vec![]),
        (1, vec![2]),
        (2, vec![2, 6]),
        (3, vec![2, 6]),
        (4, vec![2, 6]),
        (5, vec![2]),
        (6, vec![2]),
        (7, vec![]),
        (8, vec![]),
        (9, vec![]),
    ] {
        let guides: Vec<_> = (0..25)
            .filter(|x| buffer[(*x, y)].symbol() == "▎")
            .collect();
        assert_eq!(guides, expected, "row {y}");
    }
    assert_eq!(buffer[(10, 2)].symbol(), "i");
    assert_eq!(buffer[(15, 2)].symbol(), " ");
    assert_eq!(w.document.snapshot().to_string(), text);
    assert!(!w.document.is_dirty());

    // The two lines supplying the indentation can both be outside the pane.
    terminal.backend_mut().resize(25, 3);
    for c in "4gg".chars() {
        w.handle(Input::Char(c));
    }
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    assert_eq!(w.view.top_line, 3);
    let cell = &terminal.backend().buffer()[(6, 0)];
    assert_eq!(cell.symbol(), "▎");
    assert_eq!(
        cell.fg,
        den::theme::Theme::MACCHIATO.active_indent_guide.into()
    );
}

#[test]
fn active_indent_tracks_the_cursor_row_and_stops_at_dedents() {
    use den::theme::Theme;
    use ratatui::style::Color;

    let text = "root\n    outer\n        inner\n\n        more\n    middle\n        sibling\nroot";
    let mut w = Workspace::new(Document::from_text(text));
    assert_eq!(w.document.indent_unit(), "    ");
    let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
    for (key, highlighted) in [
        ('j', vec![(2, 1), (2, 2), (2, 3), (2, 4), (2, 5), (2, 6)]),
        ('j', vec![(6, 2), (6, 3), (6, 4)]),
        ('j', vec![(6, 2), (6, 3), (6, 4)]), // An inherited blank-line indent.
        ('G', vec![]),
    ] {
        w.handle(Input::Char(key));
        terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
        let buffer = terminal.backend().buffer();
        let mut actual = Vec::new();
        for row in 0..8 {
            for col in [2, 6] {
                let cell = &buffer[(col, row)];
                if cell.symbol() == "▎"
                    && cell.fg == Color::from(Theme::MACCHIATO.active_indent_guide)
                {
                    actual.push((col, row));
                }
            }
        }
        assert_eq!(actual, highlighted);
    }
}

#[test]
fn only_the_focused_split_highlights_an_indent_guide() {
    use den::theme::Theme;
    use ratatui::style::Color;

    let mut w = Workspace::new(Document::from_text("root\n  child"));
    let mut terminal = Terminal::new(TestBackend::new(45, 12)).unwrap();
    w.handle(Input::Char('j'));
    w.handle(Input::Control('w'));
    w.handle(Input::Char('v'));
    let check = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace, focused| {
        terminal.draw(|f| terminal_ui::render(f, w)).unwrap();
        let guide_colors: Vec<_> = (0..45)
            .filter_map(|col| {
                let cell = &terminal.backend().buffer()[(col, 1)];
                (cell.symbol() == "▎").then_some(cell.fg)
            })
            .collect();
        let mut expected = [Color::from(Theme::MACCHIATO.indent_guide); 2];
        expected[focused] = Theme::MACCHIATO.active_indent_guide.into();
        assert_eq!(guide_colors, expected);
    };
    check(&mut terminal, &mut w, 1);
    w.handle(Input::Control('h'));
    check(&mut terminal, &mut w, 0);
}

#[test]
fn tab_guides_are_clipped_without_moving_text_and_keep_selection_colors() {
    use ratatui::style::Color;

    let mut w = Workspace::new(Document::from_text("\tfirst\r\n\t\t 界\r\n\tlast\r\nplain"));
    assert_eq!(w.document.indent_unit(), "\t");
    let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
    for c in "j$V".chars() {
        w.handle(Input::Char(c));
    }
    w.view.left_column = 1;
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(2, 1)].symbol(), " "); // The first guide is scrolled away.
    assert_eq!(buffer[(3, 1)].symbol(), "▎");
    assert_eq!(buffer[(3, 1)].fg, Color::Rgb(0xca, 0xd3, 0xf5));
    assert_eq!(buffer[(3, 1)].bg, Color::Rgb(0x49, 0x4d, 0x64));
    assert_eq!(buffer[(6, 1)].symbol(), "界");
    assert_eq!(
        terminal.backend_mut().get_cursor_position().unwrap(),
        Position::new(6, 1)
    );
}

#[test]
fn generated_pane_interactions_keep_cursor_in_focus_and_picker_disposable() {
    let mut terminal = Terminal::new(TestBackend::new(61, 17)).unwrap();
    let mut w = Workspace::new(Document::from_text("hello 界\r\n  world\r\n"));
    for key in [
        Input::Char(':'),
        Input::Paste("vsplit".into()),
        Input::Enter,
    ] {
        w.handle(key);
    }
    assert_eq!(w.pane_count(), 2);
    let mut trace = Vec::new();
    draw_document(&mut terminal, &mut w);
    let mut seed = 123456789_u64;
    for step in 0..200 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let choice = (seed >> 32) % 9;
        trace.push(choice);
        match choice {
            0 | 1 => {
                w.handle(Input::Control(if choice == 0 { 'h' } else { 'l' }));
            }
            2 => {
                for key in [Input::Char('i'), Input::Paste("👩‍💻".into()), Input::Escape] {
                    w.handle(key);
                }
            }
            3 => {
                w.handle(Input::Char('u'));
            }
            4 => {
                w.handle(Input::Control('r'));
            }
            5 => {
                w.handle(Input::Char('j'));
            }
            6 => {
                w.handle(Input::Char('k'));
            }
            7 => {
                let (width, height) = [(37, 6), (61, 17), (80, 9)][(step / 3) % 3];
                terminal.backend_mut().resize(width, height);
            }
            8 => {
                // Compare complete frames, not the diff backend's stored
                // continuation cells for wide glyphs.
                w.message.clear(); // Compare the pane with no transient message.
                let before = draw_document(&mut terminal, &mut w).buffer.clone();
                let height = before.area.height - 1;
                let width = before.area.width as usize;
                w.handle(Input::Char('s'));
                w.handle(Input::Char(' '));
                assert!(w.picker().is_some());
                draw_document(&mut terminal, &mut w);
                w.handle(Input::Control('c'));
                assert!(w.picker().is_none());
                let after = draw_document(&mut terminal, &mut w);
                let changed = (0..width * height as usize)
                    .find(|&cell| after.buffer.content()[cell] != before.content()[cell]);
                assert_eq!(
                    changed, None,
                    "picker left a changed editor cell at step {step}; actions: {trace:?}"
                );
            }
            _ => unreachable!(),
        }
        draw_document(&mut terminal, &mut w);
        let cursor = terminal.backend_mut().get_cursor_position().unwrap();
        let size = terminal.backend().buffer().area;
        let (_, pane) = w
            .layout_panes(size.width, size.height - 1)
            .into_iter()
            .find(|(id, _)| *id == w.active_pane())
            .unwrap();
        assert!(
            (pane.x..pane.x + pane.width).contains(&cursor.x)
                && (pane.y..pane.y + pane.height).contains(&cursor.y),
            "cursor {cursor:?} escaped focused pane {pane:?} at step {step}; actions: {trace:?}"
        );
    }
}

#[test]
fn git_file_picker_keeps_file_type_colors_on_selected_and_unselected_rows() {
    use den::theme::Theme;
    use ratatui::style::Color;
    use std::{fs, process::Command};

    let dir = tempfile::tempdir().unwrap();
    let files = ["a.py", "b.ts", "c.tsx", "d.yml", "e.jsonc", "f.lock"];
    for name in files {
        fs::write(dir.path().join(name), "fixture\n").unwrap();
    }
    for args in [&["init", "-q"][..], &["add", "-f", "--", "."][..]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let mut w = Workspace::new(Document::open(&dir.path().join(files[0])).unwrap());
    w.handle(Input::Char('s'));
    let mut effect = w.handle(Input::Char('f'));
    while let Some(Effect::Picker(request)) = effect {
        effect = w.finish_picker(request.run());
    }
    let mut terminal = Terminal::new(TestBackend::new(135, 35)).unwrap();
    let theme: Theme = serde_json::from_str(r##"{"picker_icons":{"json":"#123456"}}"##).unwrap();
    let row = |terminal: &Terminal<TestBackend>, glyph, color, selected| {
        let cell = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .find(|cell| cell.symbol() == glyph)
            .unwrap_or_else(|| panic!("missing {glyph}"));
        assert_eq!(cell.fg, color, "{glyph}");
        assert_eq!(
            cell.bg == Color::from(theme.picker_selection),
            selected,
            "{glyph}"
        );
    };
    terminal
        .draw(|f| terminal_ui::render_with_theme(f, &mut w, &theme))
        .unwrap();
    row(&terminal, "", Color::Rgb(255, 188, 3), true);
    row(&terminal, "", Color::Rgb(81, 154, 186), false);
    row(&terminal, "", Color::Rgb(19, 84, 191), false);
    row(&terminal, "", Color::Rgb(215, 0, 0), false);
    row(&terminal, "", Color::Rgb(18, 52, 86), false);
    row(&terminal, "", Color::Rgb(187, 187, 187), false);
    w.handle(Input::Down);
    terminal
        .draw(|f| terminal_ui::render_with_theme(f, &mut w, &theme))
        .unwrap();
    row(&terminal, "", Color::Rgb(255, 188, 3), false);
    row(&terminal, "", Color::Rgb(81, 154, 186), true);
}

#[test]
fn explicit_wrap_controls_only_change_the_focused_window() {
    let text = "x".repeat(64);
    let mut w = Workspace::new(Document::from_text(&text));
    let mut terminal = Terminal::new(TestBackend::new(44, 10)).unwrap();
    let keys = |w: &mut Workspace, keys: &str| {
        for key in keys.chars() {
            w.handle(Input::Char(key));
        }
    };
    keys(&mut w, ":vsplit");
    w.handle(Input::Enter);
    let second = |terminal: &mut Terminal<TestBackend>, w: &mut Workspace| {
        draw_document(terminal, w);
        let buffer = terminal.backend().buffer();
        assert!((0..21).all(|x| buffer[(x, 1)].symbol() != "x"));
        (23..44).any(|x| buffer[(x, 1)].symbol() == "x")
    };
    assert!(!second(&mut terminal, &mut w));
    keys(&mut w, "]ow]ow");
    assert!(second(&mut terminal, &mut w));
    keys(&mut w, "[ow[ow");
    assert!(!second(&mut terminal, &mut w));
    keys(&mut w, "yow");
    assert!(second(&mut terminal, &mut w));
    assert_eq!(w.document.snapshot().to_string(), text);
}

fn draw_document<'a>(
    terminal: &'a mut Terminal<TestBackend>,
    workspace: &mut Workspace,
) -> ratatui::CompletedFrame<'a> {
    terminal
        .draw(|f| terminal_ui::render(f, workspace))
        .unwrap()
}

#[test]
fn status_shows_only_the_focused_inputs_recording_slot() {
    let mut term = Terminal::new(TestBackend::new(60, 18)).unwrap();
    let mut w = Workspace::new(Document::from_text("abc"));
    let status = |term: &mut Terminal<TestBackend>, w: &mut Workspace| -> String {
        let frame = draw_document(term, w);
        (0..60).map(|x| frame.buffer[(x, 17)].symbol()).collect()
    };
    let keys = |w: &mut Workspace, text: &str| {
        for c in text.chars() {
            w.handle(if c == '\x1b' {
                Input::Escape
            } else {
                Input::Char(c)
            });
        }
    };
    keys(&mut w, "qa");
    assert!(status(&mut term, &mut w).contains("[rec @a]"));
    keys(&mut w, ":abc\x1bqb");
    let label = status(&mut term, &mut w);
    assert!(label.contains("[rec @b]"));
    assert!(!label.contains("[rec @a]"));
    keys(&mut w, "q\x1b");
    assert!(status(&mut term, &mut w).contains("[rec @a]"));
    keys(&mut w, "q:buffers");
    w.handle(Input::Enter);
    assert!(w.picker().is_some());
    keys(&mut w, "\x1bqc");
    assert!(status(&mut term, &mut w).contains("[rec @c]"));
}

#[test]
fn rows_past_the_document_are_blank_without_hiding_real_tildes() {
    let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
    let mut w = Workspace::new(Document::from_text("~\n\nlast"));
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(2, 0)].symbol(), "~");
    assert_eq!(buffer[(0, 1)].symbol(), "1");
    assert_eq!(buffer[(2, 1)].symbol(), " ");
    for y in 3..6 {
        assert!((0..20).all(|x| buffer[(x, y)].symbol() == " "));
    }
}

#[test]
fn relative_numbers_use_each_panes_cursor_and_keep_its_absolute_line() {
    use ratatui::style::Color;

    let mut terminal = Terminal::new(TestBackend::new(41, 18)).unwrap();
    let mut w = Workspace::new(Document::from_text(&"line\n".repeat(15)));
    for c in "10gg:vsplit".chars() {
        w.handle(Input::Char(c));
    }
    w.handle(Input::Enter);
    for c in "3k".chars() {
        w.handle(Input::Char(c));
    }
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let buffer = terminal.backend().buffer();
    let number = |x, y| format!("{}{}", buffer[(x, y)].symbol(), buffer[(x + 1, y)].symbol());
    assert_eq!(number(0, 9), "10");
    assert_eq!(number(0, 8), " 1");
    assert_eq!(number(0, 11), " 2");
    assert_eq!(number(21, 6), "7 ");
    assert_eq!(number(21, 5), " 1");
    assert_eq!(number(21, 9), " 3");
    assert_eq!(buffer[(0, 9)].fg, Color::Rgb(0xb7, 0xbd, 0xf8));
    assert_eq!(buffer[(1, 8)].fg, Color::Rgb(0x49, 0x4d, 0x64));
}

#[test]
fn document_control_characters_are_not_written_as_terminal_commands() {
    let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
    let mut w = Workspace::new(Document::from_text("hello\x1b[2J\x07world"));
    terminal.draw(|f| terminal_ui::render(f, &mut w)).unwrap();
    let cells = terminal.backend().buffer().content();
    assert!(cells.iter().all(|c| !c.symbol().contains(['\x1b', '\x07'])));
}

#[test]
fn input_translation_handles_control_shift_repeat_release_and_paste() {
    let send = KeyEvent::new(KeyCode::Enter, Modifiers::CONTROL);
    assert!(matches!(
        terminal_ui::translate(Event::Key(send)),
        Some(FrontendEvent::Input(Input::Control('\r')))
    ));
    let mut key = KeyEvent::new(KeyCode::Char('S'), Modifiers::NONE);
    key.modifiers = Modifiers::CONTROL | Modifiers::SHIFT;
    assert!(matches!(
        terminal_ui::translate(Event::Key(key)),
        Some(FrontendEvent::Input(Input::Control('s')))
    ));
    key.kind = KeyEventKind::Release;
    assert!(terminal_ui::translate(Event::Key(key)).is_none());
    key.kind = KeyEventKind::Repeat;
    key.modifiers = Modifiers::NONE;
    key.code = KeyCode::Char('j');
    assert!(matches!(
        terminal_ui::translate(Event::Key(key)),
        Some(FrontendEvent::Input(Input::Char('j')))
    ));
    assert!(matches!(
        terminal_ui::translate(Event::Paste(":q!".into())),
        Some(FrontendEvent::Input(Input::Paste(_)))
    ));
    key.modifiers = Modifiers::ALT;
    assert!(terminal_ui::translate(Event::Key(key)).is_none());
}

#[test]
fn save_in_insert_mode_splits_history_without_losing_mode_or_grouping() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, "").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    for c in "iabc".chars() {
        w.handle(Input::Char(c));
    }
    let Some(den::workspace::Effect::Save {
        request,
        quit_after,
    }) = w.handle(Input::Control('s'))
    else {
        panic!()
    };
    w.finish_save(request.write(), quit_after);
    assert_eq!(w.modal.mode(), Mode::Insert);
    assert!(!w.document.is_dirty());
    w.handle(Input::Char('d'));
    w.handle(Input::Escape);
    w.handle(Input::Char('u'));
    assert_eq!(w.document.snapshot().to_string(), "abc");
    assert!(!w.document.is_dirty());
    w.handle(Input::Char('u'));
    assert_eq!(w.document.snapshot().to_string(), "");
}
