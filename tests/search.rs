use den::{
    document::Document,
    editing::{Command, Input, Mode},
    workspace::{Effect, SearchRequest, SearchWorker, Workspace},
};

fn keys(w: &mut Workspace, keys: &str) -> Option<Effect> {
    let mut effect = None;
    for c in keys.chars() {
        let input = match c {
            '\n' => Input::Enter,
            '\x1b' => Input::Escape,
            '\x14' => Input::Control('t'),
            _ => Input::Char(c),
        };
        // A later keystroke can supersede a queued preview before the worker runs.
        assert!(effect.is_none() || matches!(effect, Some(Effect::Search(_))));
        effect = w.handle(input);
    }
    effect
}

fn request(effect: Option<Effect>) -> SearchRequest {
    let Some(Effect::Search(request)) = effect else {
        panic!("expected search request")
    };
    request
}

#[test]
fn word_search_is_literal_respects_boundaries_and_starts_before_the_current_word() {
    let mut w = Workspace::new(Document::from_text("foo foobar foo foo"));
    let mut worker = SearchWorker::default();
    let search = request(keys(&mut w, "2l#"));
    w.finish_search(worker.run(search));
    assert_eq!(w.view.cursor, 15);
    keys(&mut w, "nN");
    assert_eq!(w.view.cursor, 15);
    keys(&mut w, "02*");
    assert_eq!(w.view.cursor, 15);

    let mut w = Workspace::new(Document::from_text(".* .*"));
    let search = request(keys(&mut w, "*"));
    w.finish_search(worker.run(search));
    assert_eq!(w.view.cursor, 3);
}

#[test]
fn whole_word_search_excludes_decomposed_accent_extensions_in_both_directions() {
    let mut w = Workspace::new(Document::from_text("e e\u{301} eel e"));
    let mut worker = SearchWorker::default();
    let first = request(keys(&mut w, "*"));
    w.finish_search(worker.run(first));
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(2), 2))
    );
    keys(&mut w, "#");
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn fuzzy_clusters_do_not_alias_and_repeat_uses_the_rank_under_the_caret() {
    let mut worker = SearchWorker::default();
    let mut w = Workspace::new(Document::from_text("skip 👩‍🚀 👩‍💻"));
    let emoji = request(keys(&mut w, "/\x14👩‍💻\n"));
    w.finish_search(worker.run(emoji));
    assert_eq!(w.view.cursor, "skip 👩‍🚀 ".len());
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(1), 1))
    );

    let mut w = Workspace::new(Document::from_text("start\nfb fb fb\nf____b"));
    let ranked = request(keys(&mut w, "/\x14fb\n"));
    w.finish_search(worker.run(ranked));
    keys(&mut w, "w");
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(2), 4))
    );
    keys(&mut w, "n");
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(3), 4))
    );
}

#[test]
fn fuzzy_smart_case_observes_case_inside_decomposed_letters() {
    let mut worker = SearchWorker::default();
    for (needle, hits) in [("e\u{301}b", 3), ("E\u{301}b", 1)] {
        let mut w = Workspace::new(Document::from_text(
            "start\ne\u{301}b\nE\u{301}b\nE\u{301}B",
        ));
        let scan = request(keys(&mut w, &format!("/\x14{needle}\n")));
        w.finish_search(worker.run(scan));
        assert_eq!(
            w.view.search_position(w.document.revision()),
            Some((Some(1), hits))
        );
    }
}

#[test]
fn dense_ascii_exact_search_preserves_all_matches_below_the_cap() {
    let source = "abc XYZ\nabc xyz\n".repeat(100_000);
    let mut w = Workspace::new(Document::from_text(&source));
    let mut worker = SearchWorker::default();
    let search = request(keys(&mut w, "/xyz\n"));
    w.finish_search(worker.run(search));
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(1), 200_000))
    );
    assert_eq!(w.view.cursor, 4);
}

#[test]
fn search_highlights_follow_revision_and_ignore_late_results_after_escape() {
    let mut w = Workspace::new(Document::from_text("one two two"));
    let mut worker = SearchWorker::default();
    let pending = request(keys(&mut w, "/two\n"));
    w.finish_search(worker.run(pending));
    assert_eq!(
        w.view.search_highlights(w.document.revision()),
        &[4..7, 8..11]
    );
    keys(&mut w, ":noh\n");
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    keys(&mut w, "n");
    assert_eq!(
        w.view.search_highlights(w.document.revision()),
        &[4..7, 8..11]
    );
    keys(&mut w, "x");
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    let response = worker.run(request(keys(&mut w, "n")));
    keys(&mut w, "\x1b");
    w.finish_search(response);
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
}

#[test]
fn search_counts_wrap_and_repeat_in_both_directions_without_editing() {
    let original = "fox cat cat cat";
    let mut w = Workspace::new(Document::from_text(original));
    let mut worker = SearchWorker::default();
    assert!(keys(&mut w, "2/").is_none());
    assert_eq!(w.modal.prompt_prefix(), '/');
    assert_eq!(w.modal.mode(), Mode::Command);
    let search = request(keys(&mut w, "cat\n"));
    assert_eq!(w.view.cursor, 0);
    w.finish_search(worker.run(search));
    let position = |w: &Workspace| w.view.search_position(w.document.revision());
    assert_eq!(w.view.cursor, 8);
    assert_eq!(position(&w), Some((Some(2), 3)));
    assert!(w.message.is_empty());
    assert!(keys(&mut w, "2n").is_none());
    assert_eq!(w.view.cursor, 4);
    assert_eq!(position(&w), Some((Some(1), 3)));
    assert!(keys(&mut w, "N").is_none());
    assert_eq!(w.view.cursor, 12);
    assert_eq!(position(&w), Some((Some(3), 3)));
    assert!(keys(&mut w, "?\n").is_none());
    assert_eq!(w.view.cursor, 8);
    keys(&mut w, "nN");
    assert_eq!(w.view.cursor, 8);
    assert!(!w.document.is_dirty());
    assert_eq!(w.document.history_len(), 1);
    assert_eq!(w.document.snapshot().to_string(), original);
}

#[test]
fn search_position_tracks_preview_and_hides_with_stale_or_dismissed_highlights() {
    let mut w = Workspace::new(Document::from_text("skip e\u{301} hit hit"));
    let mut worker = SearchWorker::default();
    let position = |w: &Workspace| w.view.search_position(w.document.revision());
    let pending = request(keys(&mut w, "/\x14\x14(?<=e)\\p{M}|hit"));
    assert_eq!(position(&w), None);
    w.finish_search(worker.run(pending));
    assert_eq!(position(&w), Some((Some(1), 3))); // Hit starts inside a grapheme.
    keys(&mut w, "\n");
    assert_eq!(position(&w), Some((Some(1), 3)));
    keys(&mut w, "n");
    assert_eq!(position(&w), Some((Some(2), 3)));
    keys(&mut w, "0");
    assert_eq!(position(&w), Some((None, 3)));
    let pending = request(keys(&mut w, "/skip"));
    w.finish_search(worker.run(pending));
    assert_eq!(position(&w), Some((Some(1), 1)));
    keys(&mut w, "\x1b\x1b");
    assert_eq!(position(&w), Some((None, 3)));
    keys(&mut w, ":noh\n");
    assert_eq!(position(&w), None);
    keys(&mut w, "n");
    assert_eq!(position(&w), Some((Some(1), 3)));
    keys(&mut w, "x");
    assert_eq!(position(&w), None);
}

#[test]
fn pcre2_searches_across_crlf_and_handles_graphemes_and_zero_width_hits() {
    let original = "skip\r\ne\u{301}é\r\nword\r\nnext";
    let mut w = Workspace::new(Document::from_text(original));
    let mut worker = SearchWorker::default();
    let search = request(keys(&mut w, "/\x14\x14(?<=e)\\p{M}|é\n"));
    w.finish_search(worker.run(search));
    assert_eq!(w.view.cursor, "skip\r\n".len());
    keys(&mut w, "n");
    assert_eq!(w.view.cursor, "skip\r\ne\u{301}".len());
    let search = request(keys(&mut w, "/\x14\x14^word\\Rnext$\n"));
    w.finish_search(worker.run(search));
    assert_eq!(w.cursor_line(), 2);
    let search = request(keys(&mut w, "/\x14\x14(?=.)\n"));
    w.finish_search(worker.run(search));
    assert_eq!(w.cursor_column(), 1);
    let search = request(keys(&mut w, "/\x14\x14\\z\n"));
    w.finish_search(worker.run(search));
    assert_eq!(w.cursor_line(), 3);
    assert_eq!(w.cursor_column(), 3);
    assert!(w.document.snapshot().is_grapheme_boundary(w.view.cursor));
}

#[test]
fn old_results_do_not_jump_and_repeating_after_an_edit_uses_the_new_revision() {
    let mut w = Workspace::new(Document::from_text("first x second x"));
    let mut worker = SearchWorker::default();
    let old = worker.run(request(keys(&mut w, "/first\n")));
    keys(&mut w, "\x1b");
    let latest = request(keys(&mut w, "/x\n"));
    w.finish_search(old);
    assert_eq!(w.view.cursor, 0);
    w.finish_search(worker.run(latest));
    assert_eq!(w.view.cursor, 6);
    keys(&mut w, "x");
    let stale = worker.run(request(keys(&mut w, "n")));
    keys(&mut w, "h");
    assert_eq!(
        w.view.cursor, 6,
        "motion is blocked while the repeat is pending"
    );
    keys(&mut w, "\x1bh");
    w.finish_search(stale);
    assert_eq!(w.view.cursor, 5);
    let fresh = request(keys(&mut w, "n"));
    w.finish_search(worker.run(fresh));
    assert_eq!(w.view.cursor, 14);
}

#[test]
fn cold_direct_searches_do_not_dispatch_edits_at_the_origin() {
    let source = "hit ORIGIN\nnext\nhit TARGET";
    let mut worker = SearchWorker::default();
    for command in ["*", "v2l//"] {
        let mut w = Workspace::new(Document::from_text(source));
        let search = request(keys(&mut w, command));
        keys(&mut w, "ddQ");
        assert_eq!(w.document.snapshot().to_string(), source);
        assert!(!w.should_quit);
        w.finish_search(worker.run(search));
        assert_eq!(w.cursor_line(), 2);
        keys(&mut w, "x");
        assert!(w.document.snapshot().to_string().ends_with("it TARGET"));
        let fresh = request(keys(&mut w, "n"));
        keys(&mut w, "ddQ\x1b");
        w.finish_search(worker.run(fresh));
        assert_eq!(w.cursor_line(), 2);
        assert!(w.document.snapshot().to_string().starts_with("hit ORIGIN"));
    }
}

#[test]
fn empty_submission_reuses_the_remembered_rank_and_grapheme_hit() {
    let mut worker = SearchWorker::default();
    for (text, command, before, after) in [
        ("start\nfb fb fb\nf____b", "/\x14fb\nn", 2, 3),
        (
            "start\ne\u{301} one\ne\u{301} two",
            "/\x14\x14\\p{M}\n",
            1,
            2,
        ),
    ] {
        let mut w = Workspace::new(Document::from_text(text));
        let (submit, repeat) = command.split_once('\n').unwrap();
        let scan = request(keys(&mut w, &format!("{submit}\n")));
        w.finish_search(worker.run(scan));
        keys(&mut w, repeat);
        let current = |w: &Workspace| w.view.search_position(w.document.revision()).unwrap().0;
        assert_eq!(current(&w), Some(before));
        assert!(keys(&mut w, "/\n").is_none());
        assert_eq!(current(&w), Some(after));
    }
}

#[test]
fn reload_invalidates_a_direct_search_but_does_not_release_destructive_typeahead() {
    let mut worker = SearchWorker::default();
    let fresh = "hit ORIGIN FRESH\nnext\nhit TARGET";
    for cancel in [Input::Escape, Input::Control('c')] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.txt");
        std::fs::write(&path, "hit ORIGIN\nnext\nhit TARGET").unwrap();
        let mut w = Workspace::open(&path).unwrap();
        let old_reply = worker.run(request(keys(&mut w, "*")));
        std::fs::write(&path, fresh).unwrap();
        let observation = w.prepare_file_check().unwrap().read();
        w.finish_file_check(observation);
        keys(&mut w, "xddQ");
        w.finish_search(old_reply);
        keys(&mut w, "xddQ");
        assert_eq!(w.view.cursor, 0);
        assert_eq!(w.document.snapshot().to_string(), fresh);
        assert!(!w.should_quit);
        w.handle(cancel);
        keys(&mut w, "x");
        assert!(
            w.document
                .snapshot()
                .to_string()
                .starts_with("it ORIGIN FRESH")
        );
    }
}

#[test]
fn external_reload_keeps_an_accepted_submission_pending_until_the_fresh_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("target.txt");
    std::fs::write(&path, "origin\ntarget").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let mut worker = SearchWorker::default();
    let stale = request(keys(&mut w, "/target\n"));
    let revised = "origin\nother\ntarget\ntarget";
    std::fs::write(&path, revised).unwrap();
    let observation = w.prepare_file_check().unwrap().read();
    w.finish_file_check(observation);
    keys(&mut w, "xddQ");
    assert_eq!(w.prompt().unwrap().text, "target");
    w.finish_search(worker.run(stale));
    assert_eq!(w.cursor_line(), 0);
    let fresh = w.next_search_refresh(std::time::Instant::now()).0.unwrap();
    w.finish_search(worker.run(fresh));
    assert_eq!(w.cursor_line(), 2);
    assert!(w.prompt().is_none());
    assert_eq!(w.document.snapshot().to_string(), revised);
    assert!(!w.should_quit);
}

#[test]
fn external_reload_requests_a_fresh_preview_for_the_open_draft() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("target.txt");
    std::fs::write(&path, "origin\ntarget").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let mut worker = SearchWorker::default();
    let old = request(keys(&mut w, "/target"));
    std::fs::write(&path, "origin\nother\ntarget\ntarget").unwrap();
    let observation = w.prepare_file_check().unwrap().read();
    w.finish_file_check(observation);
    w.finish_search(worker.run(old));
    assert_eq!(w.prompt().unwrap().text, "target");
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    let (fresh, _) = w.next_search_refresh(std::time::Instant::now());
    w.finish_search(worker.run(fresh.unwrap()));
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(1), 2))
    );
    assert_eq!(w.cursor_line(), 2);
    keys(&mut w, "\x1b\x1b");
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn visible_highlights_refresh_after_edits_without_moving_the_cursor() {
    use std::time::{Duration, Instant};
    let mut w = Workspace::new(Document::from_text("hit\nno\n"));
    let mut worker = SearchWorker::default();
    let first = request(keys(&mut w, "/hit\n"));
    w.finish_search(worker.run(first));
    let highlights = w.view.search_highlights(w.document.revision());
    assert_eq!(highlights.len(), 1);
    assert_eq!(highlights[0], 0..3);
    keys(&mut w, "2Gccnew hit\u{1b}");
    let now = Instant::now();
    let (pending, due) = w.next_search_refresh(now);
    assert!(pending.is_none());
    let due = due.unwrap();
    assert!(due >= now + Duration::from_millis(100));
    let stale = w.next_search_refresh(due).0.unwrap();
    keys(&mut w, "ggx");
    w.finish_search(worker.run(stale));
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    let due = w.next_search_refresh(due).1.unwrap();
    let fresh = w.next_search_refresh(due).0.unwrap();
    let before = w.view.cursor;
    w.finish_search(worker.run(fresh));
    let ranges = w.view.search_highlights(w.document.revision());
    assert_eq!(ranges.len(), 1);
    assert_eq!(w.document.slice(ranges[0].clone()), "hit");
    assert_eq!(w.view.cursor, before);
    keys(&mut w, "u");
    let due = w.next_search_refresh(due).1.unwrap();
    let canceled = w.next_search_refresh(due).0.unwrap();
    keys(&mut w, "\u{1b}");
    w.finish_search(worker.run(canceled));
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    assert!(w.next_search_refresh(due).1.is_none());
}

#[test]
fn another_visible_window_refreshes_its_search_on_a_shared_buffer_edit() {
    let mut w = Workspace::new(Document::from_text("hit\nspare\n"));
    let mut worker = SearchWorker::default();
    let origin = w.active_pane();
    let search = request(keys(&mut w, "/hit\n"));
    w.finish_search(worker.run(search));
    w.handle(Input::Control('w'));
    w.handle(Input::Char('s'));
    assert_ne!(w.active_pane(), origin);
    keys(&mut w, "ggI!\u{1b}");
    let due = w.next_search_refresh(std::time::Instant::now()).1.unwrap();
    let refresh = w.next_search_refresh(due).0.unwrap();
    w.finish_search(worker.run(refresh));
    let (doc, view) = w.pane_content(origin).unwrap();
    let highlights = view.search_highlights(doc.revision());
    assert_eq!(highlights.len(), 1);
    assert_eq!(highlights[0], 1..4);
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
}

fn deliver_search(w: &mut Workspace, worker: &mut SearchWorker, input: &str) {
    let request = request(keys(w, input));
    w.finish_search(worker.run(request));
}

fn edit_file(w: &mut Workspace, path: &std::path::Path) {
    if let Some(effect) = keys(w, &format!(":e {}\n", path.display())) {
        let Effect::Open(open) = effect else {
            panic!("expected file open");
        };
        w.finish_open(open.read(None));
    }
    assert_eq!(w.document.path(), Some(path));
}

#[test]
fn accepted_search_repeats_in_another_file_with_its_mode_case_and_direction() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.txt");
    let other = dir.path().join("other.txt");
    std::fs::write(&source, "foo.bar\nFOO.BAR\nfoo12\n").unwrap();
    std::fs::write(
        &other,
        "stale draft\n  FOO.BAR\n  fooXbar\n  foo.bar\n  foo32\n  foo.bar\n  FOO22\n  foo42\n",
    )
    .unwrap();
    let mut w = Workspace::open(&other).unwrap();
    let mut worker = SearchWorker::default();
    // This revisited view has its own older pattern and cached byte offsets.
    deliver_search(&mut w, &mut worker, "/stale\n");
    edit_file(&mut w, &source);
    w.layout_panes(60, 6);
    deliver_search(&mut w, &mut worker, "/\\Cfoo.bar\n");
    keys(&mut w, "\x1b");
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    // A computed preview, then a late canceled submission, must not replace it.
    deliver_search(&mut w, &mut worker, "/FOO.BAR");
    keys(&mut w, "\x1b\x1b");
    let canceled = request(keys(&mut w, "/foo12\n"));
    keys(&mut w, "\x1b");
    w.finish_search(worker.run(canceled));
    edit_file(&mut w, &other);
    assert_eq!((w.view.cursor, w.view.top_line), (0, 0));
    deliver_search(&mut w, &mut worker, "n");
    assert_eq!((w.cursor_line(), w.cursor_column()), (3, 2));
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(1), 2))
    );
    keys(&mut w, "N");
    assert_eq!((w.cursor_line(), w.cursor_column()), (5, 2));
    w.handle(Input::Control('o'));
    assert_eq!((w.cursor_line(), w.cursor_column()), (3, 2));

    edit_file(&mut w, &source);
    deliver_search(&mut w, &mut worker, "?\x14\x14(?-i:foo)\\d+\n");
    edit_file(&mut w, &other);
    keys(&mut w, "gg");
    deliver_search(&mut w, &mut worker, "n");
    assert_eq!((w.cursor_line(), w.cursor_column()), (7, 2));
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(2), 2))
    );
    keys(&mut w, "N");
    assert_eq!((w.cursor_line(), w.cursor_column()), (4, 2));
    keys(&mut w, "n");
    assert_eq!((w.cursor_line(), w.cursor_column()), (7, 2));
}

#[test]
fn words_and_visual_search_supersede_cached_queries_across_buffers() {
    for (input, expected) in [("*", 2), ("#", 3), ("viw//", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other.txt");
        std::fs::write(&other, "stale\nfood\nfoo\nfoo").unwrap();
        let mut w = Workspace::new(Document::from_text("foo foo"));
        let mut worker = SearchWorker::default();
        deliver_search(&mut w, &mut worker, input);
        edit_file(&mut w, &other);
        deliver_search(&mut w, &mut worker, "n");
        assert_eq!(w.cursor_line(), expected);
        assert!(w.message.ends_with("foo"), "{}", w.message);
        keys(&mut w, "n");
        assert!(w.message.is_empty());
    }
}

#[test]
fn visual_selection_search_keeps_a_visible_hit_and_scrolls_to_an_offscreen_hit() {
    let text = (1..=40)
        .map(|line| {
            if [1, 5, 26].contains(&line) {
                "Target"
            } else {
                "filler"
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut w = Workspace::new(Document::from_text(&text));
    w.layout_panes(60, 8);
    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "viw//");
    // A second layout pass (as on draw) must not reapply the scroll margin.
    w.layout_panes(60, 8);
    assert_eq!((w.cursor_line(), w.view.top_line), (4, 0));
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.registers.get(None).is_none());
    assert!(!w.document.is_dirty());
    w.handle(Input::Control('o'));
    assert_eq!((w.cursor_line(), w.cursor_column()), (0, 5));
    // Cached, offscreen and document-wraparound jumps keep their destinations.
    keys(&mut w, "viw//");
    assert_eq!((w.cursor_line(), w.view.top_line), (4, 0));
    keys(&mut w, "viw//");
    assert_eq!((w.cursor_line(), w.view.top_line), (25, 22));
    keys(&mut w, "viw//");
    assert_eq!((w.cursor_line(), w.view.top_line), (0, 0));
}

#[test]
fn visual_selection_search_keeps_the_top_continuation_of_a_wrapped_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wrapped.md");
    let text = format!(
        "{}Target{}Target{}",
        "x".repeat(90),
        "y".repeat(30),
        "z".repeat(100)
    );
    std::fs::write(&path, text).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(12, 8); // ten text cells per screen row
    keys(&mut w, "90l");
    // The target at byte 126 is visible but inside the bottom scroll margin.
    deliver_search(&mut w, &mut SearchWorker::default(), "v5l//");
    assert_eq!(w.view.cursor, 126);
    w.layout_panes(12, 8);
    keys(&mut w, "M");
    assert_eq!(w.view.cursor, 90, "the viewport still starts at byte 60");
}

#[test]
fn live_search_reanchors_each_prefix_and_enter_records_one_jump() {
    let mut w = Workspace::new(Document::from_text("start office offset offset"));
    let mut worker = SearchWorker::default();
    let stale = worker.run(request(keys(&mut w, "/of")));
    let partial = request(keys(&mut w, "f"));
    w.finish_search(stale);
    assert_eq!(w.view.cursor, 0);
    w.finish_search(worker.run(partial));
    assert_eq!(w.view.cursor, 6);
    assert_eq!(
        w.view.search_highlights(w.document.revision()),
        &[6..9, 13..16, 20..23]
    );
    deliver_search(&mut w, &mut worker, "s");
    assert_eq!(w.view.cursor, 13);
    deliver_search(&mut w, &mut worker, "et");
    assert_eq!(
        w.view.cursor, 13,
        "refinement must not advance to the second offset"
    );
    assert!(
        keys(&mut w, "\n").is_none(),
        "Enter reuses the completed scan"
    );
    assert_eq!(w.view.cursor, 13);
    assert_eq!(
        w.view.search_highlights(w.document.revision()),
        &[13..19, 20..26]
    );
    w.handle(Input::Control('o'));
    assert_eq!(w.view.cursor, 0);
    w.handle(Input::Control('o'));
    assert_eq!(w.message, "No older jump");
    keys(&mut w, "n");
    assert_eq!(w.view.cursor, 13);
}

#[test]
fn preview_and_commit_place_matches_like_neovim_in_an_unwrapped_pane() {
    let text = (1..=150)
        .map(|line| format!("mark{line:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut worker = SearchWorker::default();
    // Measured with Neovim 0.12.6, nowrap, scrolloff=4, and a 28-row pane.
    // Tuples use one-based document/viewport lines. Check near the thresholds
    // in both directions as well as a far hit and the bottom edge.
    for (top, target, expected_top) in [
        (1, 23, 1),
        (1, 28, 5),
        (1, 42, 19),
        (1, 43, 29),
        (1, 54, 41),
        (1, 100, 87),
        (1, 150, 123),
        (81, 75, 71),
        (81, 73, 69),
        (81, 72, 59),
        (81, 5, 1),
    ] {
        let mut w = Workspace::new(Document::from_text(&text));
        w.layout_panes(100, 28);
        w.view.cursor = w.document.line_start(top + 3);
        w.view.top_line = top - 1;
        let prefix = if target >= top + 4 { '/' } else { '?' };
        deliver_search(&mut w, &mut worker, &format!("{prefix}mark{target:03}"));
        w.ensure_visible(96, 28);
        assert_eq!(
            (w.cursor_line() + 1, w.cursor_column(), w.view.top_line + 1),
            (target, 0, expected_top)
        );
        assert!(keys(&mut w, "\n").is_none());
        w.ensure_visible(96, 28);
        assert_eq!(
            (w.cursor_line() + 1, w.cursor_column(), w.view.top_line + 1),
            (target, 0, expected_top)
        );
    }
}

#[test]
fn refining_a_search_positions_the_match_from_the_original_viewport() {
    let text = (1..=90)
        .map(|line| match line {
            42 => "    office",
            43 => "    offset",
            _ => "no match",
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut w = Workspace::new(Document::from_text(&text));
    w.layout_panes(100, 28);
    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "/off");
    assert_eq!(
        (w.cursor_line() + 1, w.cursor_column(), w.view.top_line + 1),
        (42, 4, 19)
    );
    deliver_search(&mut w, &mut worker, "set");
    assert_eq!(
        (w.cursor_line() + 1, w.cursor_column(), w.view.top_line + 1),
        (43, 4, 29)
    );
    keys(&mut w, "\x1b\x1b");
    assert_eq!((w.view.cursor, w.view.top_line), (0, 0));
    deliver_search(&mut w, &mut worker, "/offset\n");
    assert_eq!(
        (w.cursor_line() + 1, w.cursor_column(), w.view.top_line + 1),
        (43, 4, 29)
    );
}

#[test]
fn canceling_search_restores_a_wrapped_viewport_without_a_draw() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.md");
    std::fs::write(&path, "0123456789".repeat(24) + "\nneedle\n").unwrap();
    let mut w = Workspace::open(&path).unwrap();
    w.layout_panes(12, 12);
    keys(&mut w, "139l30h");
    assert_eq!(w.view.cursor, 109);

    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "/needle");
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 0));
    keys(&mut w, "\x1b\x1b");
    assert_eq!(w.view.cursor, 109);
    keys(&mut w, "M");
    // The earlier rightward motion scrolled the long line to its sixth
    // continuation. A fresh layout from the logical line alone would land at 80.
    assert_eq!(w.view.cursor, 110);
}

#[test]
fn escape_restores_the_origin_viewport_and_previous_search() {
    let mut w = Workspace::new(Document::from_text(
        "prior\nstart\nskip\nmore\nother\nfar offset",
    ));
    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "/prior\n");
    keys(&mut w, "j");
    let origin = w.view.cursor;
    w.ensure_visible(20, 3);
    let viewport = (w.view.top_line, w.view.left_column);
    deliver_search(&mut w, &mut worker, "/off");
    w.ensure_visible(20, 3);
    assert_eq!(w.cursor_line(), 5);
    assert_ne!(w.view.top_line, viewport.0);
    let late = worker.run(request(keys(&mut w, "s")));
    keys(&mut w, "\x1b");
    assert_eq!(w.prompt().unwrap().mode, Mode::Normal);
    assert_eq!(w.cursor_line(), 5);
    keys(&mut w, "\x1b");
    assert!(w.prompt().is_none());
    assert_eq!(w.view.cursor, origin);
    assert_eq!((w.view.top_line, w.view.left_column), viewport);
    w.finish_search(late);
    assert_eq!(w.view.cursor, origin);
    assert_eq!(
        w.view.search_highlights(w.document.revision()),
        std::slice::from_ref(&(0..5))
    );
    keys(&mut w, "n");
    assert_eq!(w.view.cursor, 0);
}

#[test]
fn backward_count_and_invalid_or_empty_previews() {
    let mut w = Workspace::new(Document::from_text("off1 off2 off3 start"));
    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "$2?\x14\x14off");
    assert_eq!(w.view.cursor, 5);
    deliver_search(&mut w, &mut worker, "[");
    assert_eq!(w.view.cursor, 19);
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    let partial = request(w.handle(Input::Backspace));
    w.finish_search(worker.run(partial));
    assert_eq!(w.view.cursor, 5);
    assert!(w.handle(Input::Control('u')).is_none());
    assert_eq!(w.view.cursor, 19);
    assert!(w.view.search_highlights(w.document.revision()).is_empty());
    w.handle(Input::Control('c'));
    assert!(w.prompt().is_none());
}

#[test]
fn exact_smart_case_prefix_and_visual_selection_are_literal() {
    let mut w = Workspace::new(Document::from_text(
        "foo.bar Foo.bar fooXbar foo.bar\n\\Ctext \\Ctext",
    ));
    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "/foo.bar\n");
    assert_eq!(w.view.cursor, 8);
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(2), 3))
    );
    deliver_search(&mut w, &mut worker, "/\\Cfoo.bar\n");
    assert_eq!(w.view.cursor, 24);
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(2), 2))
    );
    deliver_search(&mut w, &mut worker, "/\\\\Ctext\n");
    assert_eq!(w.cursor_line(), 1);
    keys(&mut w, "0v5l");
    let selection = request(keys(&mut w, "//"));
    assert!(w.prompt().is_none());
    w.finish_search(worker.run(selection));
    assert_eq!(w.cursor_column(), 7);
    assert_eq!(w.modal.mode(), Mode::Normal);
    assert!(w.registers.get(None).is_none());
    keys(&mut w, "n");
    assert_eq!(w.cursor_column(), 0);
}

#[test]
fn local_fuzzy_ranks_distinct_hits_and_search_drafts_are_modal_and_temporary() {
    let mut w = Workspace::new(Document::from_text("f____b\naab ab\nfb fb\n"));
    let mut worker = SearchWorker::default();
    deliver_search(&mut w, &mut worker, "/ab");
    keys(&mut w, "\x1b0v");
    assert!(matches!(w.prompt().unwrap().mode, Mode::Visual(_)));
    deliver_search(&mut w, &mut worker, "\x14");
    assert_eq!(w.prompt().unwrap().text, "ab");
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(1), 2))
    );
    w.handle(Input::Control('u'));
    deliver_search(&mut w, &mut worker, "fb");
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(1), 3))
    );
    assert_eq!(w.cursor_line(), 2);
    deliver_search(&mut w, &mut worker, "\x14");
    assert_eq!(w.prompt().unwrap().text, "fb");
    w.handle(Input::Control('u'));
    deliver_search(&mut w, &mut worker, "^fb");
    deliver_search(&mut w, &mut worker, "\x14");
    assert_eq!(w.prompt().unwrap().text, "ab");
    assert!(matches!(w.prompt().unwrap().mode, Mode::Visual(_)));
    deliver_search(&mut w, &mut worker, "\x14");
    assert_eq!(w.prompt().unwrap().text, "fb");
    keys(&mut w, "\nn");
    assert_eq!(w.cursor_line(), 2);
    keys(&mut w, "n");
    assert_eq!(w.cursor_line(), 0);
    assert_eq!(
        w.view.search_position(w.document.revision()),
        Some((Some(3), 3))
    );
    keys(&mut w, "N/\x14\x14");
    assert_eq!(w.prompt().unwrap().text, "");
    keys(&mut w, "\x14");
    assert_eq!(w.search_mode_label(), Some("Exact"));
    assert_eq!(w.prompt().unwrap().text, "");
    keys(&mut w, "\x1b\x1bn");
    assert_eq!(w.cursor_line(), 0);
}

#[test]
fn untouched_modes_keep_following_text_until_edited_even_when_cleared() {
    let mut w = Workspace::new(Document::from_text("a ab"));
    keys(&mut w, "/a\x14\x14b\x14");
    assert_eq!(w.prompt().unwrap().text, "a");
    keys(&mut w, "c\x14");
    assert_eq!(w.prompt().unwrap().text, "ac");
    w.handle(Input::Control('u'));
    keys(&mut w, "\x14");
    assert_eq!(w.prompt().unwrap().text, "ab");
    keys(&mut w, "\x14\x14");
    assert_eq!(w.prompt().unwrap().text, "");
}

#[test]
fn case_toggle_rescans_all_modes_and_survives_repeat_after_edits() {
    for (prefix, pattern, count) in [("/", "ä", 1), ("/\x14", "ä", 1), ("/\x14\x14", "Ä", 2)] {
        let mut w = Workspace::new(Document::from_text("ä Ä"));
        let mut worker = SearchWorker::default();
        keys(&mut w, &format!("{prefix}{pattern}"));
        let scan = request(w.handle(Input::Control('y')));
        w.finish_search(worker.run(scan));
        assert_eq!(w.view.search_highlights(w.document.revision()).len(), count);
        keys(&mut w, "\nA!\x1b");
        deliver_search(&mut w, &mut worker, "n");
        assert_eq!(w.view.search_highlights(w.document.revision()).len(), count);
    }
}

#[test]
fn cancellation_invalid_patterns_and_no_match_leave_the_cursor_alone() {
    let mut w = Workspace::new(Document::from_text("one two"));
    let mut worker = SearchWorker::default();
    assert!(keys(&mut w, "/two\x1b\x1b").is_none());
    let pending = request(keys(&mut w, "/two\n"));
    keys(&mut w, "\x1b");
    w.finish_search(worker.run(pending));
    assert_eq!(w.view.cursor, 0);
    let old = worker.run(request(keys(&mut w, "/two\n")));
    let before = w.document.snapshot().to_string();
    keys(&mut w, "xddQ2n");
    assert_eq!(w.document.snapshot().to_string(), before);
    assert!(!w.should_quit);
    assert_eq!(w.view.cursor, 0);
    w.finish_search(old);
    assert_eq!(w.view.cursor, 4);
    assert!(w.prompt().is_none());
    keys(&mut w, "0");
    let invalid = request(keys(&mut w, "/\x14\x14[\n"));
    w.finish_search(worker.run(invalid));
    assert!(w.message.contains("Invalid pattern"));
    assert_eq!(w.prompt().unwrap().text, "[");
    assert_eq!(w.modal.mode(), Mode::Command);
    assert!(!w.document.is_dirty());
    w.handle(Input::Backspace);
    assert!(w.message.is_empty());
    assert_eq!(w.prompt().unwrap().text, "");
    keys(&mut w, "\x1b\x1b");
    let absent = request(w.execute(Command::Search {
        pattern: "absent".into(),
        backward: true,
        count: 1,
    }));
    w.finish_search(worker.run(absent));
    assert_eq!(w.message, "Pattern not found");
    assert!(keys(&mut w, "n").is_none());
    assert_eq!(w.message, "Pattern not found");
    assert_eq!(w.view.cursor, 0);
}
