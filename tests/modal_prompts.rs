use den::{
    document::Document,
    editing::{Input, Mode, registers::RegisterName, selection::SelectionKind},
    workspace::{Effect, SearchWorker, Workspace},
};

fn key_input(key: char) -> Input {
    match key {
        '\x1b' => Input::Escape,
        '\x03' => Input::Control('c'),
        '\x12' => Input::Control('r'),
        '\x14' => Input::Control('t'),
        '\n' => Input::Enter,
        c => Input::Char(c),
    }
}

fn keys(w: &mut Workspace, sequence: &str) -> Option<Effect> {
    let mut effect = None;
    for input in sequence.chars().map(key_input) {
        if let Some(next) = w.handle(input) {
            assert!(effect.replace(next).is_none());
        }
    }
    effect
}

#[test]
fn at_colon_repeats_a_submitted_command_not_a_draft_or_restored_history() {
    let mut w = Workspace::new(Document::from_text("keep"));
    w.layout_panes(100, 30);
    w.restore_command_history(vec!["close".into()]);
    assert!(keys(&mut w, "@:").is_none());
    assert_eq!(w.message, "No previous colon command");
    assert!(keys(&mut w, ":split\n").is_none());
    assert_eq!(w.pane_count(), 2);
    assert!(w.take_shortcut_tip().is_some());
    assert_eq!(w.take_command_history_delta(), ["split"]);

    keys(&mut w, ":close\x03");
    keys(&mut w, ":invalid\n\x03");
    assert!(keys(&mut w, "2@:").is_none());
    assert_eq!(w.message, "@: takes no count");
    assert_eq!(w.pane_count(), 2);
    assert!(keys(&mut w, "@:").is_none());
    assert_eq!(w.pane_count(), 3);
    assert!(w.prompt().is_none());
    assert!(w.take_command_history_delta().is_empty());
    assert_eq!(w.take_shortcut_tip(), None);
}

#[test]
fn rejected_insert_or_change_cannot_submit_or_overwrite_a_stale_quit_draft() {
    for (command, cancel) in [("10001i", '\x1b'), ("2c6000w", '\x03')] {
        let mut w = Workspace::new(Document::from_text("abc"));
        keys(&mut w, "AX\x1b:q!\x1b");
        keys(&mut w, command);
        assert!(w.message.contains("Insert canceled"));
        assert!(keys(&mut w, "Q\n").is_none());
        assert!(!w.should_quit);
        assert_eq!(w.document.line(0), "abcX");
        assert_eq!(w.prompt().unwrap().text, "q!");
        keys(&mut w, &cancel.to_string());
        assert!(w.prompt().is_some());
        keys(&mut w, "\n");
        assert!(w.should_quit);
    }
}

#[test]
fn rejected_clipboard_change_cannot_submit_a_stale_quit_draft() {
    let mut w = Workspace::new(Document::from_text("dirty"));
    keys(&mut w, "A!\x1b:q!\x1b0\"+cc");
    assert!(w.message.contains("not available inside a prompt"));
    assert!(keys(&mut w, "ll\n").is_none());
    assert!(!w.should_quit);
    assert_eq!(w.prompt().unwrap().text, "q!");
    assert_eq!(w.document.line(0), "dirty!");
    keys(&mut w, "\x1b\x1b");
    assert!(w.prompt().is_none());
}

#[test]
fn rejected_insert_in_picker_does_not_accept_a_result_or_dismiss_on_first_escape() {
    let mut w = Workspace::new(Document::from_text("abc"));
    let mut effect = keys(&mut w, ":buffers\n");
    while let Some(Effect::Picker(request)) = effect {
        effect = w.finish_picker(request.run());
    }
    assert!(!w.picker().unwrap().is_empty());
    keys(&mut w, "\x1b10001i");
    assert!(w.message.contains("Insert canceled"));
    assert!(w.handle(Input::Enter).is_none());
    assert!(w.picker().is_some());
    keys(&mut w, "\x1b");
    assert!(w.picker().is_some());
    keys(&mut w, "\x1b");
    assert!(w.picker().is_none());
}

#[test]
fn shortcut_coaching_runs_only_on_submitted_commands_and_preserves_execution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    std::fs::write(&path, "abc").unwrap();
    let mut w = Workspace::open(&path).unwrap();

    keys(&mut w, ":write");
    assert_eq!(w.take_shortcut_tip(), None);
    keys(&mut w, "\x03");
    assert_eq!(w.take_shortcut_tip(), None);
    let Some(Effect::Save {
        quit_after: false, ..
    }) = keys(&mut w, ":write\n")
    else {
        panic!("the submitted command must still save");
    };
    assert_eq!(w.take_shortcut_tip(), Some("Tip: Ctrl-s saves the file"));
    assert_eq!(w.take_shortcut_tip(), None);

    for _ in 0..2 {
        keys(&mut w, ":noh\n");
        assert_eq!(
            w.take_shortcut_tip(),
            Some("Tip: Esc clears search highlights")
        );
    }
    w.handle(Input::Escape);
    assert_eq!(w.take_shortcut_tip(), None);
}

#[test]
fn shortcut_coaching_does_not_replace_command_errors() {
    let mut w = Workspace::new(Document::from_text("abc"));
    assert!(keys(&mut w, ":e\n").is_none());
    assert!(!w.message.is_empty());
    assert_eq!(w.take_shortcut_tip(), None);
    keys(&mut w, ":gitdiffall --invalid\n");
    assert!(w.message.contains("Unknown Git diff option"));
    assert_eq!(w.take_shortcut_tip(), None);
    assert!(w.prompt().is_some());
}

#[test]
fn command_completion_and_history_copy_are_undoable() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, ":tabne");
    let suggestions = w.prompt_suggestions().unwrap();
    assert_eq!(suggestions.rows, ["tabnew"]);
    assert_eq!(suggestions.selected, None);
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.prompt().unwrap().text, "tabnew");
    keys(&mut w, "\x1bu");
    assert_eq!(w.prompt().unwrap().text, "tabne");
    keys(&mut w, "\x03:gitdiff --here\n:--here");
    w.handle(Input::Down);
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiff --here");
    assert_eq!(w.prompt().unwrap().mode, Mode::Insert);
    keys(&mut w, "\x1bu");
    assert_eq!(w.prompt().unwrap().text, "--here");
    assert!(w.prompt_suggestions().is_none());
}

#[test]
fn command_recall_previews_without_losing_the_draft_and_submits_visible_text() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(
        &mut w,
        ":gitdiff --unified\n:gitdiff --here\n:gitdiff --unified\n:xyz\n\x03:never submitted\x03",
    );
    keys(&mut w, ":");
    assert_eq!(
        w.prompt_suggestions().unwrap().rows,
        ["gitdiff --unified", "gitdiff --here"]
    );
    for (key, row) in [
        (Input::Down, 0),
        (Input::Up, 1),
        (Input::Down, 0),
        (Input::Down, 1),
        (Input::Up, 0),
    ] {
        w.handle(key);
        let suggestions = w.prompt_suggestions().unwrap();
        assert_eq!(suggestions.selected, Some(row));
        assert_eq!(w.prompt().unwrap().text, suggestions.rows[row]);
    }
    w.handle(Input::Escape);
    assert_eq!(w.prompt().unwrap().text, "");
    keys(&mut w, "gitdiff --h");
    assert_eq!(w.prompt_suggestions().unwrap().rows, ["gitdiff --here"]);
    w.handle(Input::Left);
    let cursor = w.prompt().unwrap().cursor;
    w.handle(Input::Up);
    w.handle(Input::Down);
    assert_eq!(w.prompt().unwrap().text, "gitdiff --here");
    w.handle(Input::Escape);
    assert_eq!(w.prompt().unwrap().text, "gitdiff --h");
    assert_eq!(w.prompt().unwrap().cursor, cursor);
    assert_eq!(w.prompt().unwrap().mode, Mode::Insert);
    w.handle(Input::Up);
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiff --here");
    keys(&mut w, " --tree\x03");

    w.restore_command_history(vec!["q!".into()]);
    keys(&mut w, "ix\x1b:");
    assert_eq!(w.prompt_suggestions().unwrap().selected, None);
    w.handle(Input::Enter);
    assert!(!w.should_quit);
    keys(&mut w, ":");
    w.handle(Input::Down);
    assert_eq!(w.prompt().unwrap().text, "q!");
    assert!(!w.should_quit);
    w.handle(Input::Enter);
    assert!(w.should_quit);
    assert_eq!(w.take_command_history_delta()[0], "q!");
}

#[test]
fn ambiguous_commands_need_a_choice_and_enter_ignores_implicit_matches() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, ":pi");
    let suggestions = w.prompt_suggestions().unwrap();
    for command in [
        "pimodel",
        "pimodelnext",
        "piname",
        "pinew",
        "pithinking",
        "pithinkingnext",
    ] {
        assert!(suggestions.rows.contains(&command));
    }
    let last = suggestions.rows.last().unwrap().to_string();
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.prompt().unwrap().text, "pi");
    w.handle(Input::Up);
    assert_eq!(w.prompt().unwrap().text, last);
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.prompt().unwrap().text, last);
    keys(&mut w, "\x03:qu");
    assert!(w.handle(Input::Enter).is_none());
    assert!(!w.should_quit);
    assert_eq!(w.prompt().unwrap().text, "qu");
    keys(&mut w, "\x03:quit");
    assert_eq!(w.prompt_suggestions().unwrap().rows, ["quit!"]);
    assert!(w.handle(Input::Tab).is_none());
    assert_eq!(w.prompt().unwrap().text, "quit");
}

#[test]
fn a_sole_builtin_needs_explicit_navigation_for_enter_to_run_it() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, ":histo\n");
    assert_eq!(w.history_selection, None);
    assert_eq!(w.prompt().unwrap().text, "histo");
    w.handle(Input::Down);
    assert_eq!(w.prompt().unwrap().text, "history");
    w.handle(Input::Enter);
    assert_eq!(w.history_selection, Some(0));
    assert_eq!(w.take_command_history_delta(), ["history"]);
}

#[test]
fn command_completion_deduplicates_visible_history_and_respects_visual_context() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, ":render\n:rend");
    let suggestions = w.prompt_suggestions().unwrap();
    assert_eq!(suggestions.rows, ["render"]);
    assert_eq!(suggestions.selected, None);
    keys(&mut w, "\x03v:cop");
    let suggestions = w.prompt_suggestions().unwrap();
    assert_eq!(suggestions.rows, ["'<,'>copylink"]);
    assert_eq!(suggestions.selected, None);
}

#[test]
fn command_history_omits_the_current_draft_but_keeps_longer_matches() {
    let mut w = Workspace::new(Document::from_text("keep"));
    w.restore_command_history(vec!["gitdiffall".into(), "gitdiffall --here".into()]);
    keys(&mut w, ":gitdiffall");
    let suggestions = w.prompt_suggestions().unwrap();
    assert_eq!(suggestions.rows, ["gitdiffall --here"]);
    assert_eq!(suggestions.selected, None);
    assert!(!suggestions.is_completion(0));
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiffall");
    w.handle(Input::Down);
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiffall --here");
    assert!(w.prompt_suggestions().unwrap().rows.is_empty());
    keys(&mut w, "\x03:  gitdiffall --here ");
    assert!(w.prompt_suggestions().unwrap().rows.is_empty());
    keys(&mut w, "\x03:");
    assert_eq!(
        w.prompt_suggestions().unwrap().rows,
        ["gitdiffall", "gitdiffall --here"]
    );
}

#[test]
fn command_tab_without_a_match_does_not_edit_and_parse_errors_keep_the_draft() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, ":e example/exam");
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "e example/exam");
    keys(&mut w, "\x03:gitdiff --unifeid\n");
    assert_eq!(w.prompt().unwrap().text, "gitdiff --unifeid");
    assert!(w.message.contains("--unifeid"));
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "gitdiff --unifeid");
    keys(&mut w, "\x03:project .\n:project ");
    w.handle(Input::Down);
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "project .");
    keys(&mut w, "\x03:");
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, "");
}

#[test]
fn command_paths_follow_directories_preserve_spaces_and_ignore_stale_reads() {
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("my folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("α note.txt"), "").unwrap();
    fs::write(dir.path().join("other"), "").unwrap();
    let root = dir.path().display();
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, &format!(":w {root}/"));
    let stale = w.next_prompt_path_completion().unwrap();
    keys(&mut w, "my");
    let fresh = w.next_prompt_path_completion().unwrap();
    w.finish_completion(stale.run());
    assert!(w.prompt_suggestions().unwrap().rows.is_empty());
    w.finish_completion(fresh.run());
    let path = format!("w {root}/my folder/");
    assert_eq!(w.prompt_suggestions().unwrap().rows, [path.as_str()]);
    w.handle(Input::Tab);
    assert_eq!(w.prompt().unwrap().text, path);
    let request = w.next_prompt_path_completion().unwrap();
    w.finish_completion(request.run());
    w.handle(Input::Down);
    assert_eq!(w.prompt().unwrap().text, format!("{path}α note.txt"));
    w.handle(Input::Escape);
    assert_eq!(w.prompt().unwrap().text, path);
    w.handle(Input::Down);
    keys(&mut w, ".bak");
    assert_eq!(w.prompt().unwrap().text, format!("{path}α note.txt.bak"));

    keys(&mut w, &format!("\x03:project {root}/"));
    let request = w.next_prompt_path_completion().unwrap();
    w.finish_completion(request.run());
    assert_eq!(
        w.prompt_suggestions().unwrap().rows,
        [format!("project {root}/my folder/")]
    );
    keys(&mut w, &format!("\x03:e {root}/ot"));
    let request = w.next_prompt_path_completion().unwrap();
    w.finish_completion(request.run());
    w.handle(Input::Down);
    assert!(matches!(w.handle(Input::Enter), Some(Effect::Open(_))));
    assert_eq!(w.take_command_history_delta(), [format!("e {root}/other")]);
    keys(&mut w, ":e https://example.com/");
    assert!(w.next_prompt_path_completion().is_none());
}

#[test]
fn search_history_filters_and_tab_previews_without_submitting() {
    let mut w = Workspace::new(Document::from_text("origin\nfirst needle\nsecond needle"));
    let mut worker = SearchWorker::default();
    for query in ["first", "second"] {
        keys(&mut w, "/");
        if let Some(Effect::Search(request)) = w.handle(Input::Paste(query.into())) {
            w.finish_search(worker.run(request));
        }
        if let Some(Effect::Search(request)) = w.handle(Input::Enter) {
            w.finish_search(worker.run(request));
        }
    }
    keys(&mut w, "gg?");
    assert_eq!(w.prompt_suggestions().unwrap().rows, ["second", "first"]);
    assert_eq!(w.cursor_line(), 0);
    w.handle(Input::Up);
    assert_eq!(w.prompt_suggestions().unwrap().selected, Some(1));
    if let Some(Effect::Search(request)) = w.handle(Input::Tab) {
        w.finish_search(worker.run(request));
    }
    assert_eq!(w.prompt().unwrap().text, "first");
    assert_eq!(w.prompt_suggestions().unwrap().rows, ["first"]);
    keys(&mut w, "\x03");
    assert_eq!(w.cursor_line(), 0);
}

#[test]
fn prompt_operators_visual_undo_and_dot_use_the_document_editor() {
    let mut w = Workspace::new(Document::from_text("underlying text"));
    keys(&mut w, ":one two three\x1b0dw.");
    assert_eq!(w.prompt().unwrap().text, "three");
    keys(&mut w, "u");
    assert_eq!(w.prompt().unwrap().text, "two three");
    keys(&mut w, "\x12");
    assert_eq!(w.prompt().unwrap().text, "three");
    keys(&mut w, "viw");
    let view = w.prompt().unwrap();
    assert_eq!(view.mode, Mode::Visual(SelectionKind::Characterwise));
    assert_eq!(view.selection, Some(0..5));
    keys(&mut w, "\"ay");
    assert_eq!(
        w.registers.get(RegisterName::parse('a')).unwrap().text(),
        "three"
    );
    keys(&mut w, "\x03");
    assert!(w.prompt().is_none());
    assert_eq!(w.document.snapshot().to_string(), "underlying text");
    assert_eq!(w.document.history_len(), 1);
    keys(&mut w, "\"ap");
    assert_eq!(w.document.snapshot().to_string(), "uthreenderlying text");
}

#[test]
fn named_registers_round_trip_without_replacing_document_dot() {
    let mut w = Workspace::new(Document::from_text("alpha beta gamma"));
    keys(&mut w, "\"ayiwx: draft\x1b0\"aP");
    assert_eq!(w.prompt().unwrap().text, "alpha draft");
    keys(&mut w, "0dwu");
    assert_eq!(w.prompt().unwrap().text, "alpha draft");
    assert_eq!(w.document.line(0), "lpha beta gamma");
    keys(&mut w, "\x12\"byiw\x03");
    assert_eq!(w.document.line(0), "lpha beta gamma");

    keys(&mut w, ".");
    assert_eq!(w.document.line(0), "pha beta gamma");
    keys(&mut w, "\"bP");
    assert_eq!(w.document.line(0), "draftpha beta gamma");
}

#[test]
fn a_split_runs_only_when_submitted_to_the_workspace() {
    let mut w = Workspace::new(Document::from_text("keep"));
    w.layout_panes(100, 30);
    keys(&mut w, ":split\x1b");
    assert!(w.handle(Input::Control('w')).is_none());
    assert!(keys(&mut w, "v").is_none());
    assert!(w.message.contains("not available inside a prompt"));
    assert_eq!(w.pane_count(), 1);
    assert_eq!(w.prompt().unwrap().text, "split");
    assert_eq!(w.prompt().unwrap().mode, Mode::Normal);

    keys(&mut w, "\n");
    assert!(w.prompt().is_none());
    assert_eq!(w.pane_count(), 2);
    assert_eq!(w.document.line(0), "keep");
}

#[test]
fn completed_macros_work_across_prompts_and_documents() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, ":old\x1b0qadwq");
    assert_eq!(w.prompt().unwrap().text, "");
    keys(&mut w, "\x1biword keep\x1b0@a");
    assert_eq!(w.document.snapshot().to_string(), "keepkeep");
    keys(&mut w, ":one two\x1b0@a");
    assert_eq!(w.prompt().unwrap().text, "two");
}

#[test]
fn rejected_prompt_edit_in_a_macro_stops_before_the_destructive_suffix() {
    let mut w = Workspace::new(Document::from_text("keep"));
    keys(&mut w, "qai");
    w.handle(Input::Paste("one\ntwo".into()));
    keys(&mut w, "\x1bxq:draft\x1b0@a");
    assert_eq!(w.prompt().unwrap().text, "draft");
    assert_eq!(w.prompt().unwrap().mode, Mode::Normal);
    assert!(w.message.contains("accepts a single line"));
}

#[test]
fn nested_prompt_search_and_repeat_leave_the_document_search_intact() {
    let mut w = Workspace::new(Document::from_text(
        "start\ncat in document\nouter hit\nouter hit",
    ));
    let mut worker = SearchWorker::default();
    let mut search = |w: &mut Workspace, sequence: &str| {
        for input in sequence.chars().map(key_input) {
            if let Some(effect) = w.handle(input) {
                let Effect::Search(request) = effect else {
                    panic!("expected search work");
                };
                w.finish_search(worker.run(request));
            }
        }
    };
    search(&mut w, "/outer\n");
    assert_eq!(w.cursor_line(), 2);

    search(&mut w, ":cat once cat twice\x1b0/cat\n");
    assert_eq!(w.prompt().unwrap().text, "cat once cat twice");
    assert_eq!(w.prompt().unwrap().cursor, 9);
    search(&mut w, "n");
    assert_eq!(w.prompt().unwrap().cursor, 0);
    assert_eq!(w.cursor_line(), 2);

    search(&mut w, "\x03n");
    assert!(w.prompt().is_none());
    assert_eq!(w.cursor_line(), 3);
}

#[test]
fn picker_query_undo_and_redo_refilter_then_seed_untouched_regex_query() {
    let mut w = Workspace::new(Document::from_text(""));
    let complete = |w: &mut Workspace, mut effect| {
        while let Some(Effect::Picker(request)) = effect {
            effect = w.finish_picker(request.run());
        }
        assert!(effect.is_none());
    };
    let effect = keys(&mut w, ":buffers\n");
    complete(&mut w, effect);
    for event in [
        Input::Paste("Name stale".into()),
        Input::Escape,
        Input::Char('b'),
        Input::Char('d'),
        Input::Char('w'),
    ] {
        let effect = w.handle(event);
        complete(&mut w, effect);
    }
    let picker = w.picker().unwrap();
    assert_eq!(picker.query(), "Name ");
    assert_eq!(picker.len(), 1);
    let effect = keys(&mut w, "u");
    complete(&mut w, effect);
    assert!(w.picker().unwrap().is_empty());
    let effect = keys(&mut w, "\x12");
    complete(&mut w, effect);
    assert_eq!(w.picker().unwrap().filter_mode(), "Fuzzy");
    assert_eq!(w.picker().unwrap().len(), 1);
    let effect = w.handle(Input::Control('t'));
    complete(&mut w, effect);
    assert_eq!(w.picker().unwrap().filter_mode(), "Regex");
    assert_eq!(w.picker().unwrap().query(), "Name ");
}

#[test]
fn picker_filter_drafts_keep_separate_redo_and_pending_input() {
    let mut w = Workspace::new(Document::from_text("keep"));
    let send = |w: &mut Workspace, sequence: &str| {
        for input in sequence.chars().map(key_input) {
            let mut effect = w.handle(input);
            while let Some(Effect::Picker(request)) = effect {
                effect = w.finish_picker(request.run());
            }
            assert!(effect.is_none());
        }
    };
    send(&mut w, ":buffers\none two\x1b0x");
    assert_eq!(w.picker().unwrap().query(), "ne two");
    send(&mut w, "u0f\x14");

    assert_eq!(w.picker().unwrap().filter_mode(), "Regex");
    send(&mut w, "\x1b0dw");
    assert_eq!(w.picker().unwrap().query(), "two");
    send(&mut w, "u\x14\x14");

    assert_eq!(w.picker().unwrap().filter_mode(), "Fuzzy");
    assert_eq!(w.picker().unwrap().query(), "one two");
    send(&mut w, "t"); // Complete the Fuzzy draft's pending `ft`.
    assert_eq!(w.picker().unwrap().query_cursor(), 4);
    send(&mut w, "\x12");
    assert_eq!(w.picker().unwrap().query(), "ne two");

    send(&mut w, "\x14\x12");
    assert_eq!(w.picker().unwrap().filter_mode(), "Regex");
    assert_eq!(w.picker().unwrap().query(), "two");
}
