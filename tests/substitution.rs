use den::{
    document::Document,
    editing::{Input, Mode},
    workspace::{Effect, SearchRequest, SearchWorker, Workspace},
};

const FIXTURE: &str = "foo foo\nfoo bar foo\nfoo foo\nend\n";

fn keys(w: &mut Workspace, text: &str) {
    for key in text.chars() {
        assert!(
            w.handle(Input::Char(key)).is_none(),
            "unexpected effect from {key}"
        );
    }
}

fn scan(effect: Option<Effect>) -> SearchRequest {
    let Some(Effect::Search(request)) = effect else {
        panic!("expected a search request")
    };
    request
}

fn draft(w: &mut Workspace, text: &str) -> SearchRequest {
    keys(w, ":");
    scan(w.handle(Input::Paste(text.into())))
}

fn submit(w: &mut Workspace, text: &str) {
    let request = draft(w, text);
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.substitution_submission_pending());
    assert!(
        w.finish_search(SearchWorker::default().run(request))
            .is_none()
    );
}

fn text(w: &Workspace) -> String {
    w.document.snapshot().to_string()
}

#[test]
fn substitute_first_per_line_global_and_buffer_scopes() {
    for (command, expected) in [
        ("s/foo/bar/", "foo foo\nbar bar foo\nfoo foo\nend\n"),
        ("s/foo/bar/g", "foo foo\nbar bar bar\nfoo foo\nend\n"),
        ("%s/foo/bar/", "bar foo\nbar bar foo\nbar foo\nend\n"),
        ("%s/foo/bar/g", "bar bar\nbar bar bar\nbar bar\nend\n"),
        ("s/foo/bar", "foo foo\nbar bar foo\nfoo foo\nend\n"),
    ] {
        let mut w = Workspace::new(Document::from_text(FIXTURE));
        keys(&mut w, "j$");
        let at = w.view.cursor;
        submit(&mut w, command);
        assert!(w.prompt().is_none());
        assert_eq!(text(&w), expected, "{command}");
        assert!(w.document.is_dirty());
        keys(&mut w, "u");
        assert_eq!(text(&w), FIXTURE);
        assert_eq!(w.view.cursor, at);
        assert!(!w.document.is_dirty());
    }
}

#[test]
fn substitute_visual_prefill_limits_to_the_selected_lines_not_columns() {
    let mut w = Workspace::new(Document::from_text(FIXTURE));
    keys(&mut w, "2j$vko"); // Backward character selection within rows two and three.
    let before = w.view.cursor;
    let selection = w.view.selection.unwrap();
    let request = draft(&mut w, "s/foo/pear/g");
    assert_eq!(w.prompt().unwrap().text, "'<,'>s/foo/pear/g");
    w.finish_search(SearchWorker::default().run(request));
    assert_eq!(text(&w), FIXTURE);
    w.handle(Input::Control('c'));
    assert_eq!(w.view.cursor, before);
    assert_eq!(w.view.selection.unwrap().anchor, selection.anchor);
    assert!(matches!(w.modal.mode(), Mode::Visual(_)));
    submit(&mut w, "s/foo/pear/g");
    assert_eq!(text(&w), "foo foo\npear bar pear\npear pear\nend\n");
    assert_eq!(w.modal.mode(), Mode::Normal);
    keys(&mut w, "u");
    assert_eq!(text(&w), FIXTURE);
}

#[test]
fn substitute_confirmation_is_file_order_atomic_and_does_not_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    std::fs::write(&path, FIXTURE).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    keys(&mut w, "G");
    w.ensure_visible(80, 4);
    let origin = (w.view.cursor, w.view.top_line);
    let revision = w.document.revision();
    submit(&mut w, "%s/foo/pear/gc");
    assert_eq!(w.view.cursor, 0);
    keys(&mut w, "yn");
    assert_eq!(w.cursor_line(), 1);
    assert_eq!(w.document.revision(), revision);
    w.handle(Input::Escape);
    assert!(w.prompt().is_none());
    assert_eq!((w.view.cursor, w.view.top_line), origin);
    assert_eq!(text(&w), FIXTURE);
    assert!(!w.document.is_dirty());

    submit(&mut w, "%s/foo/pear/gc");
    keys(&mut w, "yna");
    assert_eq!(text(&w), "pear foo\npear bar pear\npear pear\nend\n");
    assert_eq!(std::fs::read_to_string(path).unwrap(), FIXTURE);
    assert_eq!(w.document.revision(), revision + 1);
    keys(&mut w, "u");
    assert_eq!(text(&w), FIXTURE);
    assert_eq!(w.view.cursor, origin.0);
}

#[test]
fn substitute_uses_pcre_per_line_with_delimiter_and_replacement_escapes() {
    let mut w = Workspace::new(Document::from_text("foo/a foo/b\r\nfoo/c\r\n"));
    submit(&mut w, r"%s/foo\/[a-z]/[&]\/\&\\/g");
    assert_eq!(text(&w), "[foo/a]/&\\ [foo/b]/&\\\r\n[foo/c]/&\\\r\n");
    submit(&mut w, r"%s#^#> #g");
    assert_eq!(text(&w), "> [foo/a]/&\\ [foo/b]/&\\\r\n> [foo/c]/&\\\r\n");
    submit(&mut w, r"%s#\]##g");
    assert_eq!(text(&w), "> [foo/a/&\\ [foo/b/&\\\r\n> [foo/c/&\\\r\n");
}

#[test]
fn substitute_reuses_accepted_exact_and_regex_searches_without_changing_them() {
    for (query, regex, expected) in [("a.b", false, "X X axb\nX"), ("a.b", true, "X A.B X\nX")] {
        let mut w = Workspace::new(Document::from_text("a.b A.B axb\na.b"));
        keys(&mut w, "/");
        if regex {
            for _ in 0..2 {
                w.handle(Input::Control('t'));
            }
        }
        let preview = scan(w.handle(Input::Paste(query.into())));
        let submission = w
            .handle(Input::Enter)
            .map(|effect| scan(Some(effect)))
            .unwrap_or(preview);
        w.finish_search(SearchWorker::default().run(submission));
        let prior = w.view.search_highlights(w.document.revision()).to_vec();
        assert!(!prior.is_empty());
        let probe = draft(&mut w, "%s//wrong/g");
        w.finish_search(SearchWorker::default().run(probe));
        w.handle(Input::Control('c'));
        assert_eq!(w.view.search_highlights(w.document.revision()), prior);
        submit(&mut w, "%s//X/g");
        assert_eq!(text(&w), expected);
    }
}

#[test]
fn substitute_keeps_invalid_and_unsupported_commands_inside_the_prompt() {
    for command in [
        "%s/[a/x/g",
        "%s//x/g",
        "%s/a/x/ge",
        r"%s/a/\1/g",
        "%s/a",
        "%s/q/z/g",
    ] {
        let mut w = Workspace::new(Document::from_text("a a"));
        keys(&mut w, ":");
        let pending = w.handle(Input::Paste(command.into()));
        assert!(w.handle(Input::Enter).is_none());
        if pending.is_some() {
            w.finish_search(SearchWorker::default().run(scan(pending)));
        }
        assert_eq!(w.prompt().unwrap().text, command);
        assert_eq!(text(&w), "a a");
        assert!(w.take_command_history_delta().is_empty());
        w.handle(Input::Control('u'));
        let fixed = scan(w.handle(Input::Paste("s/a/ok".into())));
        w.finish_search(SearchWorker::default().run(fixed));
        w.handle(Input::Enter);
        assert_eq!(text(&w), "ok a");
    }
    for source in ["e\u{301}".to_owned(), "e".repeat(4097)] {
        let mut w = Workspace::new(Document::from_text(&source));
        submit(&mut w, "%s/e/x/g");
        assert!(w.prompt().is_some());
        assert_eq!(text(&w), source);
        assert!(!w.document.is_dirty());
    }
}

#[test]
fn substitute_cancels_stale_preview_and_submitted_replies() {
    let mut w = Workspace::new(Document::from_text(FIXTURE));
    let mut worker = SearchWorker::default();
    let first = worker.run(draft(&mut w, "%s/foo/old/g"));
    w.handle(Input::Control('u'));
    let second = worker.run(scan(w.handle(Input::Paste("%s/foo/pear/g".into()))));
    w.handle(Input::Enter);
    w.finish_search(first);
    assert!(w.substitution_submission_pending());
    assert_eq!(text(&w), FIXTURE);
    w.handle(Input::Escape);
    w.finish_search(second);
    assert!(w.prompt().is_none());
    assert_eq!(text(&w), FIXTURE);
    assert!(w.take_command_history_delta().is_empty());
}

#[test]
fn substitution_reloading_invalidates_pending_and_reviewed_matches() {
    for reviewing in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.txt");
        std::fs::write(&path, FIXTURE).unwrap();
        let mut w = Workspace::open(&path).unwrap();
        let mut worker = SearchWorker::default();
        let mut reply = Some(worker.run(draft(&mut w, "%s/foo/pear/gc")));
        w.handle(Input::Enter);
        if reviewing {
            w.finish_search(reply.take().unwrap());
            keys(&mut w, "y");
        }
        std::fs::write(&path, "external revision").unwrap();
        w.finish_file_check(w.prepare_file_check().unwrap().read());
        if let Some(reply) = reply {
            w.finish_search(reply);
        }
        keys(&mut w, "axdd");
        w.handle(Input::Control('c'));
        assert!(w.prompt().is_none());
        assert_eq!(text(&w), "external revision");
        assert!(!w.document.is_dirty());
    }
}

#[test]
fn substitute_history_recall_repeat_and_usage_do_not_conflict_with_other_commands() {
    let mut w = Workspace::new(Document::from_text(FIXTURE));
    submit(&mut w, "s/foo/pear/");
    keys(&mut w, "j@");
    let repeat = scan(w.handle(Input::Char(':')));
    w.finish_search(SearchWorker::default().run(repeat));
    assert_eq!(text(&w), "pear foo\npear bar foo\nfoo foo\nend\n");
    assert_eq!(w.take_command_history_delta(), ["s/foo/pear/"]);
    assert_eq!(w.take_usage_delta().get(":s"), Some(&2));
    keys(&mut w, ":");
    let recalled = scan(w.handle(Input::Down));
    assert_eq!(w.prompt().unwrap().text, "s/foo/pear/");
    w.handle(Input::Escape);
    w.finish_search(SearchWorker::default().run(recalled));
    assert_eq!(w.prompt().unwrap().text, "");
    w.handle(Input::Control('c'));
    w.layout_panes(80, 24);
    keys(&mut w, ":sp");
    w.handle(Input::Enter);
    assert_eq!(w.pane_count(), 2);
    assert!(w.prompt().is_none());
    keys(&mut w, " r");
    assert!(w.prompt().is_none());
    assert!(w.modal.pending_keys().is_empty());
}
