use den::{
    document::Document,
    editing::{Input, Mode},
    workspace::Workspace,
};

fn keys(w: &mut Workspace, sequence: &str) {
    for key in sequence.chars() {
        let input = match key {
            '\x1b' => Input::Escape,
            _ => Input::Char(key),
        };
        assert!(
            w.handle(input).is_none(),
            "unexpected effect at {key:?} in {sequence:?}"
        );
    }
}

#[test]
fn a_retired_chord_consumes_its_suffix_but_not_the_next_command() {
    for chord in [
        " pp", " pP", " pi", " pq", " p/", " pT", " bd", " ga", " gd", " m", " xx", " xf", " tsp",
        " tsP", " tsf", " tsF",
    ] {
        let mut w = Workspace::new(Document::from_text("one two"));
        keys(&mut w, "yiw"); // A leaked `p` would actually put text.
        keys(&mut w, chord);
        assert_eq!(w.modal.mode(), Mode::Normal, "{chord:?}");
        assert!(w.modal.pending_keys().is_empty(), "{chord:?}");
        assert!(w.picker().is_none() && w.prompt().is_none() && !w.should_quit);
        assert_eq!(w.view.cursor, 0, "{chord:?}");
        assert_eq!(w.document.snapshot().to_string(), "one two", "{chord:?}");
        assert_eq!(w.take_usage_delta().len(), 1, "{chord:?}"); // Just `yiw`.
        keys(&mut w, "x");
        assert_eq!(w.document.snapshot().to_string(), "ne two", "{chord:?}");
    }
}

#[test]
fn retired_pi_annotation_preserves_visual_selection_and_visual_s_still_surrounds() {
    let mut w = Workspace::new(Document::from_text("one two"));
    keys(&mut w, "ve");
    let selection = w.view.selection.unwrap();
    let cursor = w.view.cursor;
    keys(&mut w, " pa");
    assert_eq!(w.modal.mode(), Mode::Visual(selection.kind));
    assert_eq!(w.view.selection, Some(selection));
    assert_eq!(w.view.cursor, cursor);
    assert!(w.modal.pending_keys().is_empty());
    keys(&mut w, "S)");
    assert_eq!(w.document.snapshot().to_string(), "(one) two");
}

#[test]
fn remapped_and_retired_chords_are_literal_in_insert_inputs() {
    let text = " pp tsf bd pa  p su gA";
    let mut w = Workspace::new(Document::from_text(""));
    keys(&mut w, "i");
    keys(&mut w, text);
    keys(&mut w, "\x1b");
    assert_eq!(w.document.snapshot().to_string(), text);
    keys(&mut w, ":");
    keys(&mut w, text);
    assert_eq!(w.prompt().unwrap().text, text);
}
