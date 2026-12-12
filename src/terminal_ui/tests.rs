use super::*;
use ratatui::{
    backend::{Backend, TestBackend},
    buffer::Cell,
};
use std::{fs, sync::atomic::AtomicUsize};

#[test]
fn pi_draft_status_keeps_the_current_model_and_coordinates() {
    use crate::workspace::{Effect, PiEvent, PiModel, PiRequest, PiSessionStats, PiUpdate};
    let mut workspace = Workspace::new(Document::from_text(""));
    workspace.layout_panes(100, 24);
    for key in ":pi".chars() {
        workspace.handle(Input::Char(key));
    }
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = workspace.handle(Input::Enter)
    else {
        panic!("expected a Pi session request");
    };
    let model =
        PiModel::parse(&serde_json::json!({"provider":"fixture", "id":"chosen-model"})).unwrap();
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Model(Some(model)),
    });
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    workspace.handle(Input::Enter);
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let row = |t: &Terminal<TestBackend>| -> String {
        let buffer = t.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, 23)].symbol())
            .collect()
    };
    draw(&mut terminal, &mut workspace, &mut syntax);
    let idle = row(&terminal);
    for field in ["Pi prompt", "fixture/chosen-model", "Ctrl-y sends", "ctx ?"] {
        assert!(idle.contains(field), "missing {field}: {idle}");
    }
    terminal.backend_mut().resize(28, 24);
    draw(&mut terminal, &mut workspace, &mut syntax);
    let narrow = row(&terminal);
    assert!(
        narrow.contains("ctx ?") && narrow.ends_with("1:1"),
        "{narrow:?}"
    );
    assert!(!narrow.contains("Ctrl-s"));
    terminal.backend_mut().resize(49, 24);
    draw(&mut terminal, &mut workspace, &mut syntax);
    let narrow_with_model = row(&terminal);
    assert!(
        narrow_with_model.contains("chosen-model"),
        "{narrow_with_model}"
    );
    terminal.backend_mut().resize(150, 24);
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::SessionInfo {
            id: Some("fixture-id".into()),
            name: Some("fixture chat".into()),
            thinking: Some("high".into()),
        },
    });
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::SessionStats(Some(PiSessionStats {
            context: Some((None, 200_000)),
            input: Some(12_000),
            output: Some(35),
            cache_read: Some(4200),
            cache_write: Some(12),
            cost: Some(0.021),
            ..PiSessionStats::default()
        })),
    });
    draw(&mut terminal, &mut workspace, &mut syntax);
    let stats = row(&terminal);
    for field in [
        "fixture/chosen-model",
        "thinking high",
        "ctx ?/200k",
        "↑12k ↓35 R4.2k W12",
        "$0.021",
        "fixture chat",
    ] {
        assert!(stats.contains(field), "missing {field}: {stats}");
    }
    workspace.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ended(Some("disconnected".into())),
    });
    terminal.backend_mut().resize(100, 24);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert!(row(&terminal).contains("model unavailable"));
    let disconnected = row(&terminal);
    assert!(!disconnected.contains("chosen-model") && disconnected.contains("ctx ?"));
    assert!(!disconnected.contains("200k"));
}

#[test]
fn pi_context_keeps_priority_over_long_status_and_stays_in_its_tab() {
    use crate::workspace::{Effect, PiEvent, PiModel, PiRequest, PiSessionStats, PiUpdate};

    let mut w = Workspace::new(Document::from_text("unrelated source"));
    w.layout_panes(120, 24);
    for key in " p".chars() {
        w.handle(Input::Char(key));
    }
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = w.handle(Input::Char('p')) else {
        panic!("expected a Pi session request");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Ready,
    });
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Model(PiModel::parse(
            &serde_json::json!({"provider":"fixture", "id":"atlas-vision"}),
        )),
    });
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::SessionInfo {
            id: None,
            name: Some("fixture chat".into()),
            thinking: Some("high".into()),
        },
    });
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::SessionStats(Some(PiSessionStats {
            context: Some((Some(46_000), 200_000)),
            ..Default::default()
        })),
    });
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::ExtensionStatus {
            key: "fixture".into(),
            text: Some("Extension: retained".into()),
        },
    });
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
    let row = |t: &Terminal<TestBackend>| -> String {
        let buffer = t.backend().buffer();
        (0..buffer.area.width)
            .map(|x| buffer[(x, 23)].symbol())
            .collect()
    };
    draw(&mut terminal, &mut w, &mut syntax);
    let wide = row(&terminal);
    for (field, color) in [
        ("ctx 46k/200k", Theme::MACCHIATO.syntax.enum_member),
        ("fixture/atlas-vision", Theme::MACCHIATO.overlay_border),
        ("thinking high", Theme::MACCHIATO.syntax.keyword),
        ("Extension: retained", Theme::MACCHIATO.overlay_border),
    ] {
        let x = display_width(
            &wide[..wide
                .find(field)
                .unwrap_or_else(|| panic!("missing {field}: {wide}"))],
            0,
        );
        assert_eq!(
            terminal.backend().buffer()[(x as u16, 23)].fg,
            color.into(),
            "{field}"
        );
    }

    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::ExtensionStatus {
            key: "another".into(),
            text: Some("persistent status with plenty of competing detail ".repeat(4)),
        },
    });
    terminal.backend_mut().resize(23, 24);
    draw(&mut terminal, &mut w, &mut syntax);
    let narrow = row(&terminal);
    assert!(
        narrow.contains("ctx 23%") && narrow.ends_with("1:1"),
        "{narrow}"
    );
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::ContextCompacted {
            estimated: Some(12_000),
            window: Some(200_000),
            automatic: 0,
        },
    });
    draw(&mut terminal, &mut w, &mut syntax);
    assert!(row(&terminal).contains("ctx ~6%"), "{}", row(&terminal));
    for (tokens, label) in [(None, "ctx ?"), (Some(0), "ctx 0%")] {
        w.finish_pi(PiUpdate {
            generation,
            event: PiEvent::SessionStats(Some(PiSessionStats {
                context: Some((tokens, 200_000)),
                ..Default::default()
            })),
        });
        draw(&mut terminal, &mut w, &mut syntax);
        assert!(
            row(&terminal).contains(label) && !row(&terminal).contains('~'),
            "{}",
            row(&terminal)
        );
    }

    terminal.backend_mut().resize(120, 24);
    for key in "gT".chars() {
        w.handle(Input::Char(key));
    }
    assert!(!w.is_pi_tab());
    draw(&mut terminal, &mut w, &mut syntax);
    let unrelated = row(&terminal);
    for field in [
        "ctx",
        "atlas",
        "thinking",
        "Extension:",
        "Ctrl-y sends",
        "pS",
    ] {
        assert!(!unrelated.contains(field), "leaked {field}: {unrelated}");
    }
}

#[test]
fn pi_draft_capacity_and_dirty_reference_warning_are_visible_before_choice() {
    use crate::workspace::{Effect, PiEvent, PiRequest, PiUpdate};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.txt");
    fs::write(&path, format!("{}\nend", "a".repeat(9000))).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(100, 24);
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let screen = |terminal: &Terminal<TestBackend>| -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(Cell::symbol)
            .collect()
    };
    for key in ":pi".chars() {
        w.handle(Input::Char(key));
    }
    let Some(Effect::Pi(PiRequest::Open { generation, .. })) = w.handle(Input::Enter) else {
        panic!("expected Pi open");
    };
    w.finish_pi(PiUpdate {
        generation,
        event: PiEvent::Busy,
    });
    w.handle(Input::Enter);
    w.handle(Input::Paste("b".repeat(7600)));
    draw(&mut terminal, &mut w, &mut syntax);
    let status = screen(&terminal);
    for field in ["592 B left", "Ctrl-y queues", "Ctrl-g steers"] {
        assert!(status.contains(field), "missing {field}: {status}");
    }
    w.handle(Input::Escape);
    for key in "gTix".chars() {
        w.handle(Input::Char(key));
    }
    w.handle(Input::Escape);
    for key in "ggVG pa".chars() {
        w.handle(Input::Char(key));
    }
    terminal.backend_mut().resize(30, 15);
    draw(&mut terminal, &mut w, &mut syntax);
    let choices = screen(&terminal);
    assert!(choices.contains("e Excerpt from start"));
    assert!(choices.contains("r File and lines only"));
    assert!(choices.contains("omits unsaved edits"));
    assert!(w.handle(Input::Char('r')).is_none());
    assert!(w.document.is_dirty());
    for key in " pp".chars() {
        w.handle(Input::Char(key));
    }
    assert!(
        w.document
            .snapshot()
            .to_string()
            .ends_with("source.txt:1-2\n")
    );
}

fn open_status_fixture(path: &std::path::Path) -> Workspace {
    let mut workspace = Workspace::open(path).unwrap();
    // Keep the status budget independent of the platform's temp path.
    workspace.handle(Input::Char(':'));
    workspace.handle(Input::Paste(format!(
        "project {}",
        path.parent().unwrap().display()
    )));
    workspace.handle(Input::Enter);
    workspace
}

#[test]
fn coverage_uses_the_existing_gutter_and_status_row() {
    use crate::workspace::CoverageTick;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.txt");
    fs::write(&path, "Some source\n".repeat(16)).unwrap();
    let mut workspace = open_status_fixture(&path);
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
    for key in ":coverage".chars() {
        workspace.handle(Input::Char(key));
    }
    workspace.handle(Input::Enter);
    draw(&mut terminal, &mut workspace, &mut syntax);
    let (_, _, viewport) = workspace
        .pane_document_viewport(workspace.active_pane())
        .unwrap();
    let gutter = viewport.gutter - 1;
    let initial = terminal.backend().buffer();
    assert_eq!(initial[(gutter, 1)].symbol(), " ");
    let now = Instant::now();
    assert_eq!(workspace.tick_coverage(now), CoverageTick::Idle);
    workspace.handle(Input::Char('j'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    let CoverageTick::Wait(deadline) = workspace.tick_coverage(now) else {
        panic!("expected a dwell deadline after moving");
    };
    assert_eq!(workspace.tick_coverage(deadline), CoverageTick::Changed);
    draw(&mut terminal, &mut workspace, &mut syntax);
    let settled = terminal.backend().buffer().clone();
    assert_eq!(settled[(gutter, 1)].symbol(), " ");
    assert_eq!(settled[(gutter, 8)].symbol(), " ");
    let status: String = (0..120).map(|x| settled[(x, 19)].symbol()).collect();
    assert!(
        status.contains("Seen 6/17 lines") && status.ends_with("2:1"),
        "{status:?}"
    );
    for key in " xs".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let shown = terminal.backend().buffer();
    let palette = Theme::MACCHIATO.exploration;
    for x in 0..gutter {
        assert_eq!(shown[(x, 1)].bg, palette.explored_background.into());
        assert_eq!(shown[(x, 8)].bg, palette.unexplored_background.into());
        assert_eq!(shown[(x, 1)].symbol(), settled[(x, 1)].symbol());
        assert_eq!(shown[(x, 8)].symbol(), settled[(x, 8)].symbol());
    }
    assert_eq!(shown[(gutter, 1)], settled[(gutter, 1)]);
    assert_eq!(shown[(gutter, 8)], settled[(gutter, 8)]);
    assert_eq!(shown[(gutter + 1, 1)], settled[(gutter + 1, 1)]);
    let shown_status: String = (0..120).map(|x| shown[(x, 19)].symbol()).collect();
    assert_eq!(shown_status, status);
}

#[test]
fn markdown_breadcrumbs_follow_live_source_and_reader_independently() {
    use crate::workspace::Effect;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guide.md");
    let saved = "Intro\r\n\r\n# Guide\r\n\r\n![Photo](missing.png)\r\n\r\n**Install**\r\n-----------\r\n\r\n#### Linux\r\n\r\nLinux body with emoji 🐧.\r\n\r\n```md\r\n# Not a section\r\n```\r\n\r\n### macOS\r\n\r\nApple body.\r\n\r\n# Next\r\n\r\nNext body.";
    fs::write(&path, saved).unwrap();
    let mut workspace = open_status_fixture(&path);
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(120, 14)).unwrap();
    let status = |terminal: &Terminal<TestBackend>| -> String {
        (0..120)
            .map(|x| terminal.backend().buffer()[(x, 13)].symbol())
            .collect()
    };
    let caret_at = |workspace: &mut Workspace, needle: &str| {
        workspace.view.cursor = workspace
            .document
            .snapshot()
            .to_string()
            .find(needle)
            .unwrap();
    };
    draw(&mut terminal, &mut workspace, &mut syntax);
    let stale = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
    caret_at(&mut workspace, "#### Linux");
    workspace.handle(Input::Char('A'));
    workspace.handle(Input::Paste(" live".into()));
    workspace.handle(Input::Escape);
    caret_at(&mut workspace, "Linux body");
    draw(&mut terminal, &mut workspace, &mut syntax);
    syntax.finish(stale);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert!(!status(&terminal).contains("# Linux"));
    let current = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
    syntax.finish(current);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert!(
        status(&terminal).contains("# Guide > # Install > # Linux live"),
        "{}",
        status(&terminal)
    );

    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected a Markdown reader request");
    };
    workspace.finish_open(request.read(None));
    for (needle, trail) in [
        ("Intro", None),
        ("Install", Some("# Guide > # Install")),
        ("Linux body", Some("# Guide > # Install > # Linux live")),
        (
            "# Not a section",
            Some("# Guide > # Install > # Linux live"),
        ),
        ("Apple body", Some("# Guide > # Install > # macOS")),
        ("Next body", Some("# Next")),
    ] {
        caret_at(&mut workspace, needle);
        terminal
            .draw(|frame| render(frame, &mut workspace))
            .unwrap();
        let row = status(&terminal);
        assert!(row.contains("[Rendered]"), "{row}");
        assert!(!row.contains("Not a section"), "{row}");
        match trail {
            Some(trail) => assert!(row.contains(trail), "{row}"),
            None => assert!(!row.contains("# Guide"), "{row}"),
        }
        assert!(
            row.ends_with(&format!("{}:1", workspace.cursor_line() + 1)),
            "{row}"
        );
    }
    assert_eq!(fs::read_to_string(path).unwrap(), saved);
}

#[test]
fn occurrence_background_marks_only_the_motion_ring_and_never_uses_a_stale_reply() {
    use crate::lsp::{LookupResponse, LookupResult};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scope.rs");
    let text = "fn f(value: i32) {\n    let _ = value + value;\n    let value = 2; // value\n}\n";
    fs::write(&path, text).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(54, 10)).unwrap();
    let ranges: Vec<_> = text
        .match_indices("value")
        .take(3)
        .map(|(start, word)| start..start + word.len())
        .collect();
    let reply = |id| LookupResponse {
        id,
        result: Ok(LookupResult::OccurrenceRing(ranges.clone())),
    };
    let marks = |terminal: &mut Terminal<TestBackend>, workspace: &mut Workspace| -> Vec<_> {
        terminal.draw(|frame| render(frame, workspace)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..5)
            .map(|y| {
                (0..54)
                    .filter(|&x| {
                        buffer[(x, y)].bg == Color::from(Theme::MACCHIATO.symbol_occurrence)
                    })
                    .count()
            })
            .collect()
    };

    workspace.view.cursor = ranges[0].start + 1;
    let request = workspace.request_occurrence_preview().unwrap();
    workspace.handle(Input::Char('l'));
    workspace.handle(Input::Char('h'));
    workspace.finish_lookup(reply(request.id));
    assert_eq!(marks(&mut terminal, &mut workspace), [0; 5]);

    let request = workspace.request_occurrence_preview().unwrap();
    workspace.finish_lookup(reply(request.id));
    assert_eq!(marks(&mut terminal, &mut workspace), [5, 10, 0, 0, 0]);
    for &expected in &[ranges[1].start, ranges[2].start, ranges[0].start] {
        assert!(workspace.handle(Input::Control('n')).is_none());
        assert_eq!(workspace.view.cursor, expected);
        assert_eq!(marks(&mut terminal, &mut workspace), [5, 10, 0, 0, 0]);
    }
    assert!(workspace.handle(Input::Control('p')).is_none());
    assert_eq!(workspace.view.cursor, ranges[2].start);
    workspace.handle(Input::Char(':'));
    assert_eq!(marks(&mut terminal, &mut workspace), [0; 5]);
    assert!(workspace.request_occurrence_preview().is_none());
    workspace.handle(Input::Control('c'));
    let request = workspace.request_occurrence_preview().unwrap();
    workspace.handle(Input::Char('i'));
    workspace.handle(Input::Char('x'));
    workspace.handle(Input::Escape);
    workspace.finish_lookup(reply(request.id));
    assert_eq!(marks(&mut terminal, &mut workspace), [0; 5]);
}

#[test]
fn active_guide_waits_for_a_stable_block_without_holding_the_caret() {
    let mut workspace = Workspace::new(Document::from_text(
        "root\n  outer\n    transient\n  shallow\n    deep\n    same block\nroot",
    ));
    let mut terminal = Terminal::new(TestBackend::new(45, 12)).unwrap();
    let mut state = indent_guides::ActiveGuide::default();
    let start = Instant::now();
    let draw = |terminal: &mut Terminal<TestBackend>,
                workspace: &mut Workspace,
                state: &mut indent_guides::ActiveGuide,
                ms| {
        terminal
            .draw(|frame| {
                render_frame_with_decorations(
                    frame,
                    workspace,
                    &Theme::MACCHIATO,
                    None,
                    None,
                    None,
                    FrameDecorations {
                        active_guide: Some((state, start + Duration::from_millis(ms))),
                        pictures: None,
                        image_graphics: None,
                    },
                );
            })
            .unwrap();
        let caret = terminal.get_cursor_position().unwrap();
        let guides: Vec<_> = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .enumerate()
            .filter(|(_, cell)| cell.symbol() == "▎")
            .map(|(i, cell)| ((i % 45, i / 45), cell.fg))
            .collect();
        (caret, guides)
    };
    let active = Color::from(Theme::MACCHIATO.active_indent_guide);
    let outer: Vec<_> = (1..=5).map(|row| (2, row)).collect();
    let deep = vec![(4, 4), (4, 5)];
    let bright = |guides: &[((usize, usize), Color)]| {
        guides
            .iter()
            .filter(|(_, fg)| *fg == active)
            .map(|(pos, _)| *pos)
            .collect::<Vec<_>>()
    };
    for (ms, row, expected) in [
        (0, 1, &outer),
        (20, 2, &outer),
        (40, 3, &outer),
        (60, 4, &outer),
        (100, 5, &outer),
    ] {
        workspace.handle(Input::Char('j'));
        let (caret, guides) = draw(&mut terminal, &mut workspace, &mut state, ms);
        assert_eq!(caret, Position::new(2, row));
        assert_eq!(guides.len(), 8);
        assert_eq!(&bright(&guides), expected);
        if ms == 40 {
            assert_eq!(
                state.deadline(),
                None,
                "return to the shown block cancels the pending highlight"
            );
        }
    }
    assert_eq!(state.deadline(), Some(start + Duration::from_millis(180)));
    let (caret, guides) = draw(&mut terminal, &mut workspace, &mut state, 180);
    assert_eq!(caret, Position::new(2, 5));
    assert_eq!(bright(&guides), deep);
    assert_eq!(state.deadline(), None);

    workspace.handle(Input::Control('w'));
    workspace.handle(Input::Char('v'));
    workspace.handle(Input::Char('j'));
    let (caret, guides) = draw(&mut terminal, &mut workspace, &mut state, 190);
    assert_eq!(caret.y, 6);
    assert!(
        bright(&guides).is_empty(),
        "the newly focused split is unindented"
    );
    workspace.handle(Input::Control('h'));
    let (caret, guides) = draw(&mut terminal, &mut workspace, &mut state, 200);
    assert_eq!(caret, Position::new(2, 5));
    assert_eq!(bright(&guides), deep);

    workspace.handle(Input::Char('j'));
    assert_eq!(
        bright(&draw(&mut terminal, &mut workspace, &mut state, 210).1),
        deep
    );
    assert!(bright(&draw(&mut terminal, &mut workspace, &mut state, 330).1).is_empty());

    workspace.handle(Input::Char('k'));
    assert!(bright(&draw(&mut terminal, &mut workspace, &mut state, 340).1).is_empty());
    workspace.handle(Input::Char('A'));
    workspace.handle(Input::Char('!'));
    assert_eq!(
        bright(&draw(&mut terminal, &mut workspace, &mut state, 350).1),
        deep
    );
    assert_eq!(
        state.deadline(),
        None,
        "an edit must not retain an old-revision guide"
    );
}

#[test]
fn status_keeps_mode_and_position_when_breadcrumbs_do_not_fit() {
    use crate::lsp::{SymbolOutline, SymbolScope};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long-filename.rs");
    fs::write(&path, "fn alpha() {}\n").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.finish_symbol_outline(SymbolOutline {
        document: workspace.active_document_id(),
        revision: workspace.document.revision(),
        path: workspace.document.path().unwrap().to_owned(),
        roots: vec![SymbolScope {
            name: "alpha".into(),
            kind: 12,
            bytes: 0..13,
            name_end: 8,
            children: Vec::new(),
        }],
    });
    // Leave room for the absolute path even under a long runner TMPDIR.
    let wide = u16::try_from(workspace.document.path().unwrap().as_os_str().len() + 40)
        .unwrap()
        .max(120);
    for (width, expect_trail) in [(wide, true), (17, false)] {
        let mut terminal = Terminal::new(TestBackend::new(width, 7)).unwrap();
        draw(&mut terminal, &mut workspace, &mut Syntax::default());
        let status: String = (0..width)
            .map(|x| terminal.backend().buffer()[(x, 6)].symbol())
            .collect();
        assert!(
            status.contains("NORMAL") && status.contains("1:1"),
            "{status}"
        );
        assert_eq!(status.contains("󰊕 alpha"), expect_trail, "{status}");
    }
}

#[test]
fn hundred_column_guide_is_quiet_and_only_in_code() {
    let dir = tempfile::tempdir().unwrap();
    let text = "x".repeat(105);
    for (name, guide) in [("sample.rs", true), ("sample.md", false)] {
        let path = dir.path().join(name);
        fs::write(&path, &text).unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(120, 8)).unwrap();
        let mut syntax = Syntax::default();
        draw(&mut terminal, &mut workspace, &mut syntax);
        let data = terminal.backend().buffer();
        assert_eq!(data[(101, 0)].symbol(), "x");
        assert_eq!(
            data[(101, 0)].bg,
            if guide {
                Theme::MACCHIATO.overlay_background
            } else {
                Theme::MACCHIATO.background
            }
            .into()
        );
        assert_eq!(data[(100, 0)].bg, Theme::MACCHIATO.background.into());
    }
}

#[test]
fn default_prose_wrap_controls_j_without_changing_buffer_bytes_or_arrows() {
    let dir = tempfile::tempdir().unwrap();
    let text = "abcdefghijklmn👩‍💻o\u{301}pqrstuvwxyz\r\nnext\r\n";
    for (name, wraps) in [
        ("notes.md", true),
        ("notes.markdown", true),
        ("COMMIT_EDITMSG", true),
        ("example.rs", false),
        ("notes.txt", false),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, text).unwrap();
        let mut workspace = Workspace::open(&path).unwrap();
        let mut terminal = Terminal::new(TestBackend::new(16, 7)).unwrap();
        let mut syntax = Syntax::default();
        draw(&mut terminal, &mut workspace, &mut syntax);
        let buffer = terminal.backend().buffer();
        if wraps {
            assert_eq!(buffer[(0, 1)].symbol(), " ");
            assert_eq!(buffer[(2, 1)].symbol(), "👩‍💻");
            assert_eq!(buffer[(4, 1)].symbol(), "o\u{301}");
        }
        assert_eq!(
            buffer[(2, if wraps { 2 } else { 1 })].symbol(),
            "n",
            "{name}"
        );
        workspace.handle(Input::Char('j'));
        draw(&mut terminal, &mut workspace, &mut syntax);
        assert_eq!(workspace.cursor_line(), usize::from(!wraps), "{name}");
        assert_eq!(terminal.get_cursor_position().unwrap(), Position::new(2, 1));
        workspace.handle(Input::Char('k'));
        assert_eq!(workspace.view.cursor, 0);
        workspace.handle(Input::Down);
        draw(&mut terminal, &mut workspace, &mut syntax);
        assert_eq!(workspace.cursor_line(), 1);
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(2, if wraps { 2 } else { 1 })
        );
        assert_eq!(workspace.document.slice(0..workspace.document.len()), text);
        assert!(!workspace.document.is_dirty());
    }
}

#[test]
fn display_row_motions_keep_the_screen_column_across_short_and_empty_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display-rows.md");
    let text = "01234567xy\r\nABCDEFGH\r\n\r\nabcdefgh";
    fs::write(&path, text).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(10, 10)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for (keys, offset, caret) in [
        ("5l", 5, (7, 0)),
        ("gj", 5, (7, 0)), // Unmapped; do not dispatch the suffix as j.
        ("j", 9, (3, 1)),
        ("gk", 9, (3, 1)),
        ("j", 17, (7, 2)),
        ("j", 22, (2, 3)),
        ("j", 29, (7, 4)),
        ("3k", 9, (3, 1)),
        ("k", 5, (7, 0)),
        ("999k", 5, (7, 0)),
    ] {
        for key in keys.chars() {
            workspace.handle(Input::Char(key));
        }
        draw(&mut terminal, &mut workspace, &mut syntax);
        assert_eq!(workspace.view.cursor, offset, "after {keys}");
        assert_eq!(
            terminal.get_cursor_position().unwrap(),
            Position::new(caret.0, caret.1),
            "after {keys}"
        );
    }
    assert_eq!(workspace.document.slice(0..workspace.document.len()), text);
    assert!(!workspace.document.is_dirty());
}

#[test]
fn display_row_motion_selects_unicode_without_adding_a_newline() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unicode.md");
    let text = "1234567👩‍💻e\u{301}xyz\r\nsecond\r\nthird";
    fs::write(&path, text).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(10, 9)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    workspace.handle(Input::Char('v'));
    for key in "2gj".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(workspace.view.cursor, 0);
    workspace.handle(Input::Char('j'));
    for key in "2gk".chars() {
        workspace.handle(Input::Char(key));
    }
    // A wide grapheme leaves an unused cell at the end of the first row.
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(workspace.view.cursor, 7);
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "👩‍💻");
    assert_eq!(
        terminal.backend().buffer()[(2, 1)].bg,
        Theme::MACCHIATO.selection.into()
    );
    workspace.handle(Input::Char('y'));
    assert_eq!(workspace.registers.get(None).unwrap().text(), "1234567👩‍💻");
    // From the first line's continuation, dk is blocked at logical BOF.
    workspace.handle(Input::Char('j'));
    for key in "dk".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(workspace.view.cursor, 7);
    assert!(!workspace.document.is_dirty());
    for (unmapped, operator) in [("gg0dgj", "dj"), ("u2G0dgk", "dk")] {
        for key in unmapped.chars() {
            workspace.handle(Input::Char(key));
        }
        assert_eq!(workspace.document.slice(0..workspace.document.len()), text);
        for key in operator.chars() {
            workspace.handle(Input::Char(key));
        }
        assert_eq!(
            workspace.document.slice(0..workspace.document.len()),
            "third",
            "after {operator}"
        );
    }
}

#[test]
fn display_row_motion_keeps_its_preferred_column_when_entering_visual() {
    let text = format!("{}q\n{}", "A".repeat(40), "B".repeat(40));
    let mut workspace = Workspace::new(Document::from_text(&text));
    let mut terminal = Terminal::new(TestBackend::new(42, 8)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for key in "]ow12ljvjy".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(
        workspace.registers.get(None).unwrap().text(),
        "q\nBBBBBBBBBBBBB"
    );
}

#[test]
fn display_row_motion_keeps_visual_block_column_beyond_end_of_short_row() {
    let text = "abcdefghij\nxy\n1234567890\nABCDEFGHIJ";
    let mut workspace = Workspace::new(Document::from_text(text));
    let mut terminal = Terminal::new(TestBackend::new(69, 14)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for key in "]ow4l".chars() {
        workspace.handle(Input::Char(key));
    }
    workspace.handle(Input::Control('v'));
    for (keys, line) in [("2j", 2), ("2k", 0), ("j", 1)] {
        for key in keys.chars() {
            workspace.handle(Input::Char(key));
        }
        assert_eq!(workspace.cursor_line(), line, "after {keys}");
        assert_eq!(workspace.visual_block().unwrap().columns, 4..5);
    }
    for key in "y3G0P".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(
        workspace.document.slice(0..workspace.document.len()),
        "abcdefghij\nxy\ne1234567890\nABCDEFGHIJ"
    );
}

#[test]
fn rendered_prose_wraps_at_words_but_source_and_code_keep_cell_wrapping() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    fs::write(&path, "one two three\n\n```\none two three\n```").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(12, 14)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    // The source fills all ten text cells before wrapping.
    assert_eq!(terminal.backend().buffer()[(11, 0)].symbol(), "h");
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.backend().buffer()[(11, 1)].symbol(), " ");
    assert_eq!(terminal.backend().buffer()[(2, 2)].symbol(), "t");
    assert_eq!(terminal.backend().buffer()[(11, 4)].symbol(), "h");
    for key in "vjy".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(workspace.registers.get(None).unwrap().text(), "one two t");
    for key in "gg2lj".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(
        (workspace.cursor_line(), workspace.cursor_column()),
        (0, 10)
    );
    workspace.handle(Input::Char('k'));
    assert_eq!((workspace.cursor_line(), workspace.cursor_column()), (0, 2));
}

#[test]
fn full_width_reader_aligns_prose_code_caret_and_selection_with_the_gutter() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let prose = "abcd ".repeat(25) + "end";
    fs::write(&path, format!("{prose}\n\n```\n  indented code\n```")).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    let mut terminal = Terminal::new(TestBackend::new(120, 14)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    let origin = 2;
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(origin, 1)
    );
    assert_eq!(terminal.backend().buffer()[(origin, 1)].symbol(), "a");
    assert_eq!(terminal.backend().buffer()[(origin + 110, 1)].symbol(), "a");
    assert_eq!(terminal.backend().buffer()[(origin + 2, 4)].symbol(), "i");
    for key in "vj".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(origin, 2)
    );
    let buffer = terminal.backend().buffer();
    assert_eq!(
        buffer[(origin, 1)].bg,
        Color::from(Theme::default().selection)
    );
    assert_eq!(
        buffer[(origin - 1, 1)].bg,
        Color::from(Theme::default().background)
    );
    workspace.handle(Input::Char('y'));
    assert_eq!(workspace.registers.get(None).unwrap().text(), &prose[..116]);
    workspace.handle(Input::Char('G'));
    workspace.handle(Input::Char('^'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(origin + 2, 4)
    );
    for key in "Vy".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(
        workspace.registers.get(None).unwrap().text(),
        "  indented code\n"
    );
    for key in "gg[ow".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.get_cursor_position().unwrap(), Position::new(2, 1));
    for key in "]ow".chars() {
        workspace.handle(Input::Char(key));
    }
    let mut narrow = Terminal::new(TestBackend::new(62, 14)).unwrap();
    draw(&mut narrow, &mut workspace, &mut syntax);
    assert_eq!(narrow.get_cursor_position().unwrap(), Position::new(2, 1));
}

#[test]
fn markdown_link_inspection_keeps_then_moves_visual_focus_and_never_opens() {
    use crate::workspace::{Effect, PreviewContent};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    let destination = format!(
        "https://example.invalid/{}/END-OF-TARGET",
        "part/".repeat(60)
    );
    fs::write(
        &path,
        format!("[Cover label]({destination}) then plain text."),
    )
    .unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    let reader = workspace.active_document_id();
    let mut terminal = Terminal::new(TestBackend::new(48, 14)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    let caret = terminal.get_cursor_position().unwrap();
    let visible = |terminal: &Terminal<TestBackend>, needle: &str| {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .contains(needle)
    };
    assert!(workspace.handle(Input::Char('K')).is_none());
    assert!(
        matches!(&workspace.preview().unwrap().content, PreviewContent::LinkDestination(text) if text == &destination)
    );
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert!(visible(&terminal, "Link destination"));
    assert!(visible(&terminal, "https://example.invalid"));
    assert_eq!(terminal.get_cursor_position().unwrap(), caret);
    assert!(workspace.handle(Input::Char('K')).is_none());
    draw(&mut terminal, &mut workspace, &mut syntax);
    let overlay_caret = terminal.get_cursor_position().unwrap();
    assert_ne!(overlay_caret, caret);
    workspace.handle(Input::Char('l'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(overlay_caret.x + 1, overlay_caret.y)
    );
    workspace.handle(Input::Control('d'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert!(visible(&terminal, "END-OF-TARGET"));
    assert_eq!(workspace.view.cursor, 0);
    assert_eq!(workspace.active_document_id(), reader);
    assert!(!workspace.command_opening());
    workspace.handle(Input::Escape);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.get_cursor_position().unwrap(), caret);
    assert!(!visible(&terminal, "Link destination"));
    workspace.handle(Input::Char('$'));
    assert!(workspace.handle(Input::Char('K')).is_none());
    assert!(workspace.preview().is_none());
    assert_eq!(workspace.message, "No link under the caret");
}

#[test]
fn wide_markdown_table_cells_reflow_without_changing_caret_links_or_yanks() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    fs::write(&path, "| ID | Explanation | Outcome |\n| -- | --- | --- |\n| A | alpha bravo charlie delta echo | one two three [more](next.md) where later |\n\nAfter").unwrap();
    fs::write(dir.path().join("next.md"), "# Destination").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    let projection = workspace.document.snapshot().to_string();
    let mut terminal = Terminal::new(TestBackend::new(44, 14)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    let row = |terminal: &Terminal<TestBackend>, y| {
        (2..44)
            .map(|x| terminal.backend().buffer()[(x, y)].symbol())
            .collect::<String>()
    };
    let header = row(&terminal, 1);
    assert!(
        header.contains("Explanation") && header.contains("Outcome"),
        "{header}"
    );
    let body = row(&terminal, 3);
    assert!(
        body.contains("alpha bravo") && body.contains("one two three"),
        "{body}"
    );
    assert!(row(&terminal, 4).contains("charlie") && row(&terminal, 4).contains("more"));
    assert!(row(&terminal, 6).trim().is_empty());
    assert!(row(&terminal, 7).contains("After"));
    let send = |workspace: &mut Workspace, keys: &str| {
        for key in keys.chars() {
            assert!(workspace.handle(Input::Char(key)).is_none());
        }
    };
    send(&mut workspace, "3Gl"); // Skip the hidden padding and rail after A.
    assert_eq!(workspace.view.cursor, projection.find("alpha").unwrap());
    send(&mut workspace, "fm");
    draw(&mut terminal, &mut workspace, &mut syntax);
    let caret = terminal.get_cursor_position().unwrap();
    assert_eq!(caret.y, 4);
    let cell = &terminal.backend().buffer()[(caret.x, caret.y)];
    assert_eq!(cell.symbol(), "m");
    assert!(cell.modifier.contains(Modifier::UNDERLINED));
    send(&mut workspace, "jk");
    assert_eq!(workspace.view.cursor, projection.find("more").unwrap());
    send(&mut workspace, "vl");
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(
        terminal.backend().buffer()[(caret.x, caret.y)].bg,
        Color::from(Theme::default().selection)
    );
    send(&mut workspace, "y[ow");
    assert_eq!(workspace.registers.get(None).unwrap().text(), "mo");
    draw(&mut terminal, &mut workspace, &mut syntax);
    let unwrapped_caret = terminal.get_cursor_position().unwrap();
    assert_eq!(unwrapped_caret.y, 3);
    assert_eq!(
        terminal.backend().buffer()[(unwrapped_caret.x, unwrapped_caret.y)].symbol(),
        "m"
    );
    send(&mut workspace, "]ow");
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.get_cursor_position().unwrap(), caret);
    assert_eq!(workspace.document.snapshot().to_string(), projection);
    workspace.handle(Input::Char('g'));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('f')) else {
        panic!("expected the wrapped table link to open")
    };
    workspace.finish_open(request.read(None));
    assert_eq!(workspace.document.snapshot().to_string(), "Destination");
}

#[test]
fn a_table_too_narrow_to_reflow_scrolls_all_its_rows_together() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    fs::write(&path, "| abcdefghijklmnop | Label |\n| --- | --- |\n| ABCDEFGHIJKLMNOP | [click](next.md) |\n\nAfter").unwrap();
    fs::write(dir.path().join("next.md"), "# Destination").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    let mut terminal = Terminal::new(TestBackend::new(16, 12)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    workspace.handle(Input::Char('$'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    let row = |y| {
        (2..16)
            .map(|x| terminal.backend().buffer()[(x, y)].symbol())
            .collect::<String>()
    };
    assert!(row(1).ends_with("│ Label"));
    assert!(row(3).ends_with("│ click"));
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(15, 1)
    );
    for key in "2j".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(15, 3)
    );
    workspace.handle(Input::Char('g'));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('f')) else {
        panic!("expected table link open")
    };
    workspace.finish_open(request.read(None));
    assert_eq!(workspace.document.snapshot().to_string(), "Destination");
}

#[test]
fn picture_rows_are_reserved_but_never_cursor_stops() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(16, 12, image::Rgb([12, 34, 56]))
        .save(dir.path().join("photo.png"))
        .unwrap();
    std::fs::write(&path, "Before\n\n![A photo](photo.png)\n\nAfter").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    workspace.set_picture_graphics(true);
    let mut terminal = Terminal::new(TestBackend::new(64, 20)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    let (_, _, viewport) = workspace
        .pane_document_viewport(workspace.active_pane())
        .unwrap();
    let layout = viewport.wrapped.as_ref().unwrap();
    assert!(
        layout
            .rows
            .iter()
            .filter(|row| row.start.picture_row != 0)
            .count()
            >= 3
    );
    for (keys, line) in [("j", 1), ("j", 2), ("k", 1), ("k", 0), ("2j", 2), ("2k", 0)] {
        for key in keys.chars() {
            workspace.handle(Input::Char(key));
        }
        assert_eq!(workspace.cursor_line(), line, "after {keys}");
    }
    for key in "[ow[i".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let (_, _, viewport) = workspace
        .pane_document_viewport(workspace.active_pane())
        .unwrap();
    assert!(!viewport.wraps_prose());
    assert!(
        viewport
            .wrapped
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.start.picture_row != 0)
    );
}

#[test]
fn image_jump_reveals_the_complete_picture_from_below_the_fold() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(16, 12, image::Rgb([12, 34, 56]))
        .save(dir.path().join("photo.png"))
        .unwrap();
    std::fs::write(
        &path,
        format!(
            "{}![Photo](photo.png)\n\n{}",
            "Para\n\n".repeat(7),
            "After\n\n".repeat(12)
        ),
    )
    .unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    workspace.set_picture_graphics(true);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for key in "]i".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let (_, _, viewport) = workspace
        .pane_document_viewport(workspace.active_pane())
        .unwrap();
    let layout = viewport.wrapped.as_ref().unwrap();
    assert!(viewport.picture_rows() > 0);
    assert_eq!(
        layout.rows[layout.caret_row + usize::from(viewport.picture_rows())]
            .start
            .picture_row,
        viewport.picture_rows()
    );
}

#[test]
fn photo_stacks_count_their_reserved_rows_for_viewport_motions() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(16, 12, image::Rgb([12, 34, 56]))
        .save(dir.path().join("photo.png"))
        .unwrap();
    let source = (1..=8)
        .map(|i| format!("![Photo{i}](photo.png)\n"))
        .collect::<String>();
    fs::write(&path, source).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    workspace.set_picture_graphics(true);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    workspace.handle(Input::Control('f'));
    assert_eq!(workspace.cursor_line(), 2);
    for key in "gg[owL".chars() {
        workspace.handle(Input::Char(key));
    }
    assert!(matches!(workspace.cursor_line(), 1 | 2));
    for key in "gg".chars() {
        workspace.handle(Input::Char(key));
    }
    workspace.handle(Input::Control('f'));
    assert_eq!(workspace.cursor_line(), 2);
}

#[test]
fn panorama_is_clamped_before_narrowing_and_wrap_toast_avoids_the_image() {
    use crate::workspace::Effect;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    image::RgbImage::from_pixel(3641, 1, image::Rgb([12, 34, 56]))
        .save(dir.path().join("photo.png"))
        .unwrap();
    fs::write(
        &path,
        "![Supercalifragilisticexpialidocious another word after the label](photo.png)\n\nAfter",
    )
    .unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    workspace.handle(Input::Char(' '));
    let Some(Effect::Open(request)) = workspace.handle(Input::Char('m')) else {
        panic!("expected render request")
    };
    workspace.finish_open(request.read(None));
    workspace.set_picture_graphics(true);
    let theme = Theme::default();
    for (width, height) in [(100, 30), (26, 20)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        workspace.handle(Input::Char('$'));
        let mut placements = Vec::new();
        terminal
            .draw(|frame| {
                render_frame_with_decorations(
                    frame,
                    &mut workspace,
                    &theme,
                    None,
                    Some(("Wrap off in this window", toast::Kind::Feedback)),
                    None,
                    FrameDecorations {
                        pictures: Some(&mut placements),
                        image_graphics: None,
                        active_guide: None,
                    },
                );
                pictures::hide_overlays(
                    &mut placements,
                    frame.buffer_mut(),
                    theme.background.into(),
                );
            })
            .unwrap();
        let caret = terminal.get_cursor_position().unwrap();
        assert_eq!(terminal.backend().buffer()[caret].symbol(), "]");
        assert_eq!(placements.len(), 1);
        assert_eq!(placements[0].rect.width, width - 2);
        assert_eq!(placements[0].rect.height, 1);
    }
}

#[test]
fn counted_visual_block_uses_its_new_virtual_endpoint_on_an_empty_line() {
    let text = format!(
        "{}\n\n0123456789abcdefghijklmnopqrstuvwxyzABCD",
        "A".repeat(40)
    );
    let mut workspace = Workspace::new(Document::from_text(&text));
    let mut terminal = Terminal::new(TestBackend::new(42, 9)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for key in "]ow12lj2".chars() {
        workspace.handle(Input::Char(key));
    }
    workspace.handle(Input::Control('v'));
    for key in "jd".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(
        workspace.document.slice(0..workspace.document.len()),
        format!(
            "{}\n\n23456789abcdefghijklmnopqrstuvwxyzABCD",
            "A".repeat(40)
        )
    );
}

#[test]
fn leaving_a_virtual_block_column_does_not_reuse_it_from_the_same_byte() {
    let text = format!("{}\n\n{}", "A".repeat(40), "B".repeat(40));
    let mut workspace = Workspace::new(Document::from_text(&text));
    let mut terminal = Terminal::new(TestBackend::new(42, 9)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for key in "]ow12lj".chars() {
        workspace.handle(Input::Char(key));
    }
    workspace.handle(Input::Control('v'));
    for key in "jk".chars() {
        workspace.handle(Input::Char(key));
    }
    assert_eq!(workspace.cursor_column(), 12);
    workspace.handle(Input::Escape);
    workspace.handle(Input::Char('j'));
    assert_eq!(workspace.view.cursor, workspace.document.line_start(2));
}

#[test]
fn leaving_block_on_a_real_cell_keeps_the_preferred_display_column() {
    for (text, key_after_escape, expected) in [
        (
            format!("{}{}Q\n0123456789xyz", " ".repeat(8), "A".repeat(32)),
            "jx",
            format!("{}{}Q\n123456789xyz", " ".repeat(8), "A".repeat(32)),
        ),
        (
            format!("    {}", "A".repeat(40)),
            "kr!",
            format!("!   {}", "A".repeat(40)),
        ),
    ] {
        let mut workspace = Workspace::new(Document::from_text(&text));
        let mut terminal = Terminal::new(TestBackend::new(42, 9)).unwrap();
        let mut syntax = Syntax::default();
        draw(&mut terminal, &mut workspace, &mut syntax);
        for key in "]ow".chars() {
            workspace.handle(Input::Char(key));
        }
        workspace.handle(Input::Control('v'));
        workspace.handle(Input::Char('j'));
        workspace.handle(Input::Escape);
        for key in key_after_escape.chars() {
            workspace.handle(Input::Char(key));
        }
        assert_eq!(
            workspace.document.slice(0..workspace.document.len()),
            expected
        );
    }
}

#[test]
fn unwrapped_j_and_k_move_logically_with_no_text_area() {
    let mut workspace = Workspace::new(Document::from_text("first\nsecond\nthird"));
    for (width, height) in [(2, 8), (42, 0)] {
        workspace.layout_panes(width, height);
        for (keys, line) in [("ggj", 1), ("k", 0), ("2j", 2), ("2k", 0)] {
            for key in keys.chars() {
                workspace.handle(Input::Char(key));
            }
            assert_eq!(
                workspace.cursor_line(),
                line,
                "after {keys} at {width}×{height}"
            );
        }
    }
}

#[test]
fn display_row_motion_respects_tabs_and_continuation_indentation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tabs.md");
    fs::write(&path, "\tabcdefghijklmnopqrstuv\t界e\u{301}\nnext").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(26, 8)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for (keys, offset, position) in [
        ("ll", 2, Position::new(5, 0)),
        ("j", 23, Position::new(4, 1)),
        ("k", 2, Position::new(5, 0)),
    ] {
        for key in keys.chars() {
            workspace.handle(Input::Char(key));
        }
        draw(&mut terminal, &mut workspace, &mut syntax);
        assert_eq!(workspace.view.cursor, offset, "after {keys}");
        assert_eq!(terminal.get_cursor_position().unwrap(), position);
    }
}

#[test]
fn display_row_motion_uses_the_latest_width_and_window_wrap_setting() {
    let document = Document::from_text("012345678901234567890123456789\nsecond\nthird");
    let mut workspace = Workspace::new(document);
    let mut terminal = Terminal::new(TestBackend::new(16, 9)).unwrap();
    let mut syntax = Syntax::default();
    for (width, keys, offset) in [
        (16, "j", 31),
        (16, "kyowj", 14),
        (10, "j", 22),
        (10, "gg02j", 16),
        (2, "j", 16),
        (10, "[owk", 16),
        (10, "j", 36),
    ] {
        terminal.backend_mut().resize(width, 9);
        draw(&mut terminal, &mut workspace, &mut syntax);
        for key in keys.chars() {
            workspace.handle(Input::Char(key));
        }
        assert_eq!(workspace.view.cursor, offset, "width {width}, after {keys}");
    }
}

#[test]
fn wrap_follows_the_caret_through_a_long_line_when_paging_or_resizing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.md");
    fs::write(&path, "0123456789".repeat(24) + "\nnext\n").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(12, 7)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    workspace.handle(Input::Control('d'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(workspace.view.cursor, 30);
    workspace.handle(Input::Control('u'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(workspace.view.cursor, 0);
    workspace.handle(Input::Char('$'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(workspace.view.cursor, 239);
    for width in [12, 5, 30] {
        terminal.backend_mut().resize(width, 7);
        draw(&mut terminal, &mut workspace, &mut syntax);
        let caret = terminal.get_cursor_position().unwrap();
        assert!(caret.y < 6 && caret.x < width);
        assert_eq!(terminal.backend().buffer()[caret].symbol(), "9");
        assert_eq!(workspace.view.left_column, 0);
    }
}

#[tokio::test]
async fn git_gutter_extends_vertical_signs_through_wrapped_source_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changes.md");
    let anchor = "d".repeat(24);
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q"]);
    fs::write(&path, format!("old\nstable\n{anchor}\ndeleted\ntail\n")).unwrap();
    git(&["add", "--", "changes.md"]);
    fs::write(
        &path,
        format!(
            "{}\nstable\n{}\n{anchor}\ntail\n",
            "c".repeat(24),
            "a".repeat(84)
        ),
    )
    .unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let request = workspace
        .git_refresh(workspace.git_snapshot().unwrap())
        .expect("a tracked source should request a Git baseline");
    workspace.finish_git_refresh(request.run().await);
    let mut terminal = Terminal::new(TestBackend::new(12, 20)).unwrap();
    let mut syntax = Syntax::default();
    let colors = Theme::MACCHIATO.git;
    let assert_gutter = |terminal: &Terminal<TestBackend>, row, number, (mark, color)| {
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, row)].symbol(), number, "number on row {row}");
        let sign = &buffer[(1, row)];
        assert_eq!(sign.symbol(), mark, "sign on row {row}");
        if let Some(color) = color {
            assert_eq!(sign.fg, Color::from(color), "sign color on row {row}");
        }
    };
    let changed = ("┃", Some(colors.changed));
    let added = ("┃", Some(colors.added));
    let deleted = ("▁", Some(colors.deleted));
    let blank = (" ", None);

    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_gutter(&terminal, 0, "1", changed);
    for row in 1..3 {
        assert_gutter(&terminal, row, " ", changed);
    }
    assert_gutter(&terminal, 3, "1", blank);
    assert_gutter(&terminal, 4, "2", added);
    for row in 5..13 {
        assert_gutter(&terminal, row, " ", added);
    }
    assert_gutter(&terminal, 13, "3", deleted);
    for row in 14..16 {
        assert_gutter(&terminal, row, " ", blank);
    }
    assert_gutter(&terminal, 16, "4", blank);

    terminal.backend_mut().resize(12, 7);
    for key in "3G$".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.backend().buffer()[(2, 0)].symbol(), "a");
    assert_gutter(&terminal, 0, " ", added);

    for key in "gg[ow".chars() {
        workspace.handle(Input::Char(key));
    }
    terminal.backend_mut().resize(12, 20);
    draw(&mut terminal, &mut workspace, &mut syntax);
    for (row, (number, sign)) in [
        ("1", changed),
        ("1", blank),
        ("2", added),
        ("3", deleted),
        ("4", blank),
    ]
    .into_iter()
    .enumerate()
    {
        assert_gutter(&terminal, row as u16, number, sign);
    }
}

#[test]
fn prose_continuation_preserves_indent_and_visual_selection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("indent.md");
    fs::write(&path, format!("    {}tail\n", "x".repeat(20))).unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(26, 7)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    for key in ['v', '$'] {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let buffer = terminal.backend().buffer();
    assert_eq!(buffer[(5, 1)].symbol(), " ");
    assert_eq!(buffer[(6, 1)].symbol(), "t");
    assert_eq!(buffer[(6, 1)].bg, Theme::MACCHIATO.selection.into());
    // Visual `$` leaves the caret after the selected end of the logical line.
    assert_eq!(
        terminal.get_cursor_position().unwrap(),
        Position::new(10, 1)
    );
}

#[test]
fn an_exact_width_prose_line_keeps_the_insert_caret_after_the_last_grapheme() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("exact.md");
    fs::write(&path, "abcdefgh\nnext\n").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut terminal = Terminal::new(TestBackend::new(10, 7)).unwrap();
    let mut syntax = Syntax::default();
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "n");
    workspace.handle(Input::Char('A'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    let caret = terminal.get_cursor_position().unwrap();
    assert_eq!(caret, Position::new(2, 1));
    assert_eq!(terminal.backend().buffer()[caret].symbol(), " ");
    workspace.handle(Input::Escape);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(terminal.backend().buffer()[(2, 1)].symbol(), "n");
    assert!(!workspace.document.is_dirty());
}

#[test]
fn rendered_fences_use_their_language_colors_without_changing_fallback() {
    use crate::document::rendered_markdown::render_conversation;

    let document = render_conversation([
        "A `code` sample.\n\n```Rust title=example\n// rust\n```",
        "```python\n# python\n```\n\n```unknown\n# plain\n```",
    ])
    .unwrap();
    let mut workspace = Workspace::new(document);
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
    let color_at = |terminal: &Terminal<TestBackend>, needle: &str, column: usize| {
        terminal
            .backend()
            .buffer()
            .content
            .as_chunks::<40>()
            .0
            .iter()
            .find_map(|cells| {
                let text = cells.iter().map(Cell::symbol).collect::<String>();
                text.find(needle).map(|start| cells[start + column].fg)
            })
            .unwrap()
    };
    draw(&mut terminal, &mut workspace, &mut syntax);
    let theme = Theme::MACCHIATO.syntax;
    assert_eq!(color_at(&terminal, "// rust", 0), theme.string.into());
    let result = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
    syntax.finish(result);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(color_at(&terminal, "// rust", 0), theme.comment.into());
    assert_eq!(color_at(&terminal, "# python", 0), theme.comment.into());
    assert_eq!(color_at(&terminal, "# plain", 0), theme.string.into());
    assert_eq!(color_at(&terminal, "A code", 2), theme.string.into());
}

#[test]
fn unchanged_syntax_color_survives_edits_and_late_highlight_results() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.rs");
    fs::write(&path, "// sentinel\nfn example() {}\n").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
    let sentinel = |terminal: &Terminal<TestBackend>| -> Vec<Cell> {
        (2..13)
            .map(|x| terminal.backend().buffer()[(x, 0)].clone())
            .collect()
    };
    let comment = Theme::MACCHIATO.syntax.comment.into();
    let parse = |syntax: &mut Syntax| syntax.next_request().unwrap().run(&AtomicUsize::new(0));
    draw(&mut terminal, &mut workspace, &mut syntax);
    let initial = parse(&mut syntax);
    syntax.finish(initial);
    draw(&mut terminal, &mut workspace, &mut syntax);
    let expected = sentinel(&terminal);
    assert_eq!(
        expected.iter().map(Cell::symbol).collect::<String>(),
        "// sentinel"
    );
    assert!(expected.iter().all(|cell| cell.fg == comment));

    // Resolve this revision but withhold it from the renderer until a newer edit.
    for input in [
        Input::Char('j'),
        Input::Char('A'),
        Input::Char(' '),
        Input::Escape,
    ] {
        workspace.handle(input);
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let pending = sentinel(&terminal);
    let late = parse(&mut syntax);

    for key in "0i// ".chars() {
        workspace.handle(Input::Char(key));
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let more_edits = sentinel(&terminal);
    let before_late = terminal.backend().buffer().clone();
    syntax.finish(late);
    draw(&mut terminal, &mut workspace, &mut syntax);
    assert_eq!(
        &before_late,
        terminal.backend().buffer(),
        "an obsolete result changed the screen"
    );

    let current = parse(&mut syntax);
    syntax.finish(current);
    draw(&mut terminal, &mut workspace, &mut syntax);
    let edited = &terminal.backend().buffer()[(5, 1)];
    assert_eq!(edited.symbol(), "f");
    assert_eq!(edited.fg, comment, "the edited code is now a comment");
    assert_eq!(
        sentinel(&terminal),
        expected,
        "the latest parse restores the unchanged comment"
    );
    for (phase, cells) in [("single edit", pending), ("more edits", more_edits)] {
        for (column, (actual, expected)) in cells.iter().zip(&expected).enumerate() {
            assert_eq!(
                (actual.symbol(), actual.fg),
                (expected.symbol(), expected.fg),
                "unchanged cell {column} lost syntax color during {phase} while waiting for a worker result"
            );
        }
    }
}

#[test]
fn pending_highlights_follow_text_shifted_by_edits_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.rs");
    fs::write(&path, "// λ tail\nfn example() {}\n").unwrap();
    let mut workspace = Workspace::open(&path).unwrap();
    let mut syntax = Syntax::default();
    let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
    draw(&mut terminal, &mut workspace, &mut syntax);
    let result = syntax.next_request().unwrap().run(&AtomicUsize::new(0));
    syntax.finish(result);
    draw(&mut terminal, &mut workspace, &mut syntax);

    for key in [Input::Char('i'), Input::Enter, Input::Escape] {
        workspace.handle(key);
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    let comment = Theme::MACCHIATO.syntax.comment.into();
    let lambda = |terminal: &Terminal<TestBackend>, x, y| {
        let cell = &terminal.backend().buffer()[(x, y)];
        assert_eq!((cell.symbol(), cell.fg), ("λ", comment));
    };
    lambda(&terminal, 5, 1);

    for key in "0llliX".chars().map(Input::Char).chain([Input::Escape]) {
        workspace.handle(key);
    }
    draw(&mut terminal, &mut workspace, &mut syntax);
    lambda(&terminal, 6, 1);
    let inserted = &terminal.backend().buffer()[(5, 1)];
    assert_eq!(
        (inserted.symbol(), inserted.fg),
        ("X", Theme::MACCHIATO.foreground.into())
    );

    workspace.handle(Input::Char('u'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    lambda(&terminal, 5, 1);
    workspace.handle(Input::Char('u'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    lambda(&terminal, 5, 0);
    workspace.handle(Input::Control('r'));
    draw(&mut terminal, &mut workspace, &mut syntax);
    lambda(&terminal, 5, 1);
}

#[test]
fn toast_preserves_caret_and_status_and_does_not_cover_prompts() {
    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    let document = Document::from_text(&format!("{}\n", "a".repeat(56)).repeat(10));
    let mut workspace = Workspace::new(document);
    for key in "8G$".chars() {
        workspace.handle(Input::Char(key));
    }
    let draw =
        |terminal: &mut Terminal<TestBackend>, workspace: &mut Workspace, note: Option<&str>| {
            let buffer = terminal
                .draw(|frame| {
                    render_frame(
                        frame,
                        workspace,
                        &Theme::MACCHIATO,
                        None,
                        note.map(|text| (text, toast::Kind::Coaching)),
                        None,
                    )
                })
                .unwrap()
                .buffer
                .clone();
            (
                buffer,
                terminal.backend_mut().get_cursor_position().unwrap(),
            )
        };
    let (base, caret) = draw(&mut terminal, &mut workspace, None);
    let (shown, current) = draw(&mut terminal, &mut workspace, Some("Tip: X"));
    assert_eq!(caret, current);
    assert_eq!(shown[(caret.x, caret.y)], base[(caret.x, caret.y)]);
    assert_eq!(shown[(0, 11)], base[(0, 11)]);
    assert_eq!(
        shown[(51, 2)].symbol(),
        "T",
        "toast defaults to the upper-right"
    );
    assert_eq!(draw(&mut terminal, &mut workspace, None).0, base);

    for key in "3G$".chars() {
        workspace.handle(Input::Char(key));
    }
    let (base, caret) = draw(&mut terminal, &mut workspace, None);
    let (shown, current) = draw(&mut terminal, &mut workspace, Some("Tip: X"));
    assert_eq!(caret, current);
    assert_eq!(shown[(caret.x, caret.y)], base[(caret.x, caret.y)]);
    assert_eq!(shown[(3, 2)].symbol(), "T", "toast moves to the upper-left");

    workspace.handle(Input::Char(':'));
    let (prompt, _) = draw(&mut terminal, &mut workspace, None);
    assert_eq!(
        draw(&mut terminal, &mut workspace, Some("Tip: X")).0,
        prompt
    );
}

#[test]
fn completion_distinguishes_matched_characters_from_the_selected_row() {
    use crate::workspace::completion::{CompletionItemView, CompletionView};

    let theme = Theme::MACCHIATO;
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    let mut check = |selected| {
        let mut menu = Rect::default();
        let buffer = terminal
            .draw(|frame| {
                menu = completion::paint(
                    frame,
                    frame.area(),
                    frame.area(),
                    Position::new(12, 0),
                    CompletionView {
                        tab_hint: "Tab: accept",
                        prefix: "pu".into(),
                        items: [
                            "push",
                            "product",
                            "push_mut",
                            "publish",
                            "republic",
                            "reproduce",
                            "input",
                            "output",
                            "pursue",
                        ]
                        .into_iter()
                        .map(CompletionItemView::word)
                        .collect(),
                        selected,
                        documentation: None,
                    },
                    &theme,
                )
                .unwrap()
                .0;
            })
            .unwrap()
            .buffer;
        for i in 0..2 {
            let y = menu.y + 1 + i;
            let p = &buffer[(menu.x + 2, y)];
            let second = &buffer[(menu.x + 3, y)];
            assert_eq!(p.symbol(), "p");
            assert_eq!(p.fg, theme.overlay_foreground.into());
            assert!(p.modifier.contains(Modifier::BOLD));
            assert_eq!(second.symbol(), if i == 0 { "u" } else { "r" });
            assert_eq!(
                second.fg,
                if i == 0 {
                    theme.overlay_foreground
                } else {
                    theme.overlay_muted
                }
                .into()
            );
            assert_eq!(
                second.modifier.contains(Modifier::BOLD),
                i == 0 || i as usize == selected
            );
            let suffix = &buffer[(menu.x + 4, y)];
            assert_eq!(suffix.fg, theme.overlay_muted.into());
            assert_eq!(
                suffix.bg,
                if i as usize == selected {
                    theme.selection
                } else {
                    theme.overlay_background
                }
                .into()
            );
            assert_eq!(
                suffix.modifier.contains(Modifier::BOLD),
                i as usize == selected
            );
            let kind = &buffer[(menu.right() - 6, y)];
            assert_eq!(kind.symbol(), "W");
            assert_eq!(kind.fg, theme.completion_kind.into());
            assert_eq!(
                kind.modifier.contains(Modifier::BOLD),
                i as usize == selected
            );
        }
        let thumb = &buffer[(menu.right() - 1, menu.y + 1)];
        assert_eq!(thumb.symbol(), " ");
        assert_eq!(thumb.bg, theme.completion_scroll_thumb.into());
    };
    check(0);
    check(1);
}

#[test]
fn import_completion_prefers_the_use_path_to_type_detail_in_a_narrow_pane() {
    use crate::workspace::completion::{CompletionItemView, CompletionView, Kind};
    let theme = Theme::MACCHIATO;
    let mut terminal = Terminal::new(TestBackend::new(54, 8)).unwrap();
    terminal
        .draw(|frame| {
            completion::paint(
                frame,
                frame.area(),
                frame.area(),
                Position::new(8, 2),
                CompletionView {
                    tab_hint: "Tab: accept",
                    prefix: "HashM".into(),
                    selected: 0,
                    documentation: None,
                    items: vec![CompletionItemView {
                        label: "HashMap",
                        suffix: Some("(use std::collections::HashMap)"),
                        detail: Some("HashMap<K, V, S, A>"),
                        kind: Kind::Struct,
                        is_import: true,
                    }],
                },
                &theme,
            );
        })
        .unwrap();
    let cells = terminal.backend().buffer().content();
    let screen: String = cells.iter().map(Cell::symbol).collect();
    assert!(screen.contains("HashMap (use std::collections::HashMap)"));
    assert!(!screen.contains("HashMap<K"));
    let hint = cells.iter().find(|cell| cell.symbol() == "(").unwrap();
    assert_eq!(hint.fg, theme.overlay_muted.into());
}

#[test]
fn completion_flips_above_the_caret_and_restores_the_frame_on_dismissal() {
    let mut workspace = Workspace::new(Document::from_text("alpha alpine alphabet\n\n\n\n\n\na"));
    for input in [Input::Escape, Input::Char('G'), Input::Char('A')] {
        workspace.handle(input);
    }
    workspace.ensure_visible(40, 8);
    let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
    let theme = Theme::MACCHIATO;
    let mut draw = |workspace: &mut Workspace| {
        terminal
            .draw(|frame| render_with_theme(frame, workspace, &theme))
            .unwrap()
            .buffer
            .clone()
    };
    let before = draw(&mut workspace);
    workspace.handle(Input::Control(' '));
    let menu = draw(&mut workspace);
    assert!((0..6).any(|y| (0..40).any(|x| menu[(x, y)].symbol() == "┌")));
    assert!((0..40).all(|x| menu[(x, 6)] == before[(x, 6)] && menu[(x, 7)] == before[(x, 7)]));
    workspace.handle(Input::Control('e'));
    assert_eq!(draw(&mut workspace), before);
}

#[test]
fn diagnostic_errors_underline_whole_graphemes_without_recoloring_source() {
    use crate::document::{Diagnostic, Severity};
    use std::sync::Arc;

    let mut workspace = Workspace::new(Document::from_text("😀x\nsecond line\n"));
    workspace.document.set_diagnostics(Arc::from([
        Diagnostic {
            range: 0..4,
            line: 0,
            severity: Severity::Error,
            message: "bad emoji\nexpected identifier".into(),
            source: None,
        },
        Diagnostic {
            range: 4..5,
            line: 0,
            severity: Severity::Warning,
            message: "warning for x".into(),
            source: None,
        },
    ]));
    let mut terminal = Terminal::new(TestBackend::new(60, 11)).unwrap();
    let theme = Theme::MACCHIATO;
    let before = terminal
        .draw(|frame| render_with_theme(frame, &mut workspace, &theme))
        .unwrap()
        .buffer
        .clone();
    assert_eq!(before[(2, 0)].fg, theme.foreground.into());
    for x in [2, 3] {
        assert_eq!(
            before[(x, 0)].underline_color,
            theme.virtual_text.error_foreground.into()
        );
        assert!(before[(x, 0)].modifier.contains(Modifier::UNDERLINED));
    }
    assert!(!before[(4, 0)].modifier.contains(Modifier::UNDERLINED));
    assert_eq!(before[(8, 0)].fg, theme.virtual_text.warn_foreground.into());
    assert_eq!(
        before[(9, 0)].fg,
        theme.virtual_text.error_foreground.into()
    );
    workspace.handle(Input::Char('g'));
    workspace.handle(Input::Char(';'));
    let shown = terminal
        .draw(|frame| render_with_theme(frame, &mut workspace, &theme))
        .unwrap()
        .buffer;
    for x in 0..60 {
        assert_eq!(shown[(x, 0)], before[(x, 0)]);
        assert_eq!(shown[(x, 10)], before[(x, 10)]);
    }
    let text = |y| (0..60).map(|x| shown[(x, y)].symbol()).collect::<String>();
    assert!(text(1).contains("Diagnostics"));
    assert!(text(3).contains("expected identifier"));
    assert!(!workspace.document.is_dirty());
}

#[test]
fn lsp_progress_leaves_caret_and_status_intact_and_yields_to_feedback() {
    use serde_json::json;
    use std::time::Duration;

    let now = Instant::now();
    let mut progress = Progress::default();
    for (token, title) in ["Scan roots", "Fetch metadata", "Build graph"]
        .into_iter()
        .enumerate()
    {
        progress.update(
            &json!({"token":token,"value":{"kind":"begin","title":title}}),
            now,
        );
    }
    progress.update(&json!({"token":1,"value":{"kind":"end"}}), now);
    let mut workspace = Workspace::new(Document::from_text("first\nsecond\nthird"));
    let draw = |w: &mut Workspace, width, height, toast, progress| {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let frame = terminal
            .draw(|frame| render_frame(frame, w, &Theme::MACCHIATO, None, toast, progress))
            .unwrap();
        let buffer = frame.buffer.clone();
        (
            buffer,
            terminal.backend_mut().get_cursor_position().unwrap(),
        )
    };
    let row = |buffer: &Buffer, y| {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
    };
    let base = draw(&mut workspace, 80, 24, None, None);
    let (shown, caret) = draw(
        &mut workspace,
        80,
        24,
        Some(("Saved", toast::Kind::Feedback)),
        Some((&progress, now)),
    );
    assert_eq!(caret, base.1);
    assert_eq!(row(&shown, 23), row(&base.0, 23));
    assert!(row(&shown, 2).contains("Saved") && row(&shown, 2).contains("Scan roots"));
    assert!(row(&shown, 3).contains("✓ Fetch metadata"));
    let color_of = |y, text: &str| {
        let x = row(&shown, y).chars().collect::<Vec<_>>();
        let needle: Vec<_> = text.chars().collect();
        shown[(
            x.windows(needle.len())
                .position(|part| part == needle)
                .unwrap() as u16,
            y,
        )]
            .fg
    };
    assert_eq!(
        color_of(1, "rust-analyzer"),
        Theme::MACCHIATO.overlay_border.into()
    );
    assert_eq!(
        color_of(2, "Scan roots"),
        Theme::MACCHIATO.progress_task.into()
    );
    assert_eq!(color_of(3, "✓"), Theme::MACCHIATO.overlay_muted.into());
    let completion_deadline = now + Duration::from_millis(1500);
    let (later, _) = draw(
        &mut workspace,
        80,
        24,
        None,
        Some((&progress, completion_deadline)),
    );
    assert!(row(&later, 3).contains("Build graph"));
    assert_eq!(
        progress::deadline(&progress, now),
        Some(completion_deadline)
    );
    let (compressed, _) = draw(&mut workspace, 36, 8, None, Some((&progress, now)));
    assert!(row(&compressed, 3).contains("+2 more"));
    let (feedback, _) = draw(
        &mut workspace,
        36,
        8,
        Some((
            "Save refused: the file changed on disk",
            toast::Kind::Feedback,
        )),
        Some((&progress, now)),
    );
    assert!(!row(&feedback, 1).contains("rust-analyzer"));
    assert!(row(&feedback, 2).contains("Save refused"));

    workspace.handle(Input::Char(':'));
    let (prompt, _) = draw(&mut workspace, 36, 8, None, None);
    let (with_progress, _) = draw(&mut workspace, 36, 8, None, Some((&progress, now)));
    assert_eq!(
        with_progress, prompt,
        "progress cannot paint over the input"
    );
}

fn draw(terminal: &mut Terminal<TestBackend>, workspace: &mut Workspace, syntax: &mut Syntax) {
    terminal
        .draw(|frame| {
            render_frame(
                frame,
                workspace,
                &Theme::MACCHIATO,
                Some(syntax),
                None,
                None,
            )
        })
        .unwrap();
    syntax.end_frame();
}
