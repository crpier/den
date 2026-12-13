use den::{
    document::Document,
    editing::Input,
    workspace::{UsageCounts, Workspace},
};

fn keys(workspace: &mut Workspace, keys: &str) {
    for key in keys.chars() {
        workspace.handle(match key {
            '\x1b' => Input::Escape,
            '\n' => Input::Enter,
            _ => Input::Char(key),
        });
    }
}

#[test]
fn aliases_are_independent_and_the_report_includes_never_used_bindings() {
    let mut w = Workspace::new(Document::from_text("one\ntwo"));
    w.set_usage_baseline(UsageCounts::from([("Normal j".into(), 4)]));
    keys(&mut w, "2jjk");
    w.handle(Input::Down);
    keys(&mut w, ":e\n:edit\n:edit\n:usage\n");
    let (rows, top) = w.usage_report().unwrap();
    assert_eq!(top, 0);
    assert!(rows[0].starts_with("Never used"));
    assert!(rows.iter().any(|line| line.trim() == "0  Normal gJ"));
    assert!(rows.iter().any(|line| line.trim() == "0  :quit"));
    assert!(rows.iter().any(|line| line.trim() == "1  Normal <Down>"));
    assert!(rows.iter().any(|line| line.trim() == "1  :e"));
    assert!(rows.iter().any(|line| line.trim() == "2  :edit"));
    let used = rows
        .iter()
        .position(|line| line.starts_with("Used ("))
        .unwrap();
    assert_eq!(rows[used + 1].trim(), "6  Normal j");
    keys(&mut w, "u");
    assert!(w.usage_report().unwrap().1 > 0);
    keys(&mut w, "\x1b");
    assert!(w.usage_report().is_none());
    assert_eq!(w.take_usage_delta()["Normal j"], 2);
}

#[test]
fn removed_display_row_aliases_do_not_appear_in_usage() {
    let mut w = Workspace::new(Document::from_text("one\ntwo\nthree"));
    let removed = ["Normal gj", "Normal gk", "Visual gj", "Visual gk"];
    w.set_usage_baseline(removed.map(|id| (id.into(), 5)).into());
    keys(&mut w, "gjgk2j2kvgjgk2j2k\x1b:usage\n");
    let (rows, _) = w.usage_report().unwrap();
    assert!(
        !rows
            .iter()
            .any(|row| removed.iter().any(|id| row.ends_with(id)))
    );
    let counts = w.take_usage_delta();
    for id in removed {
        assert!(!counts.contains_key(id), "{id}");
    }
    for id in ["Normal j", "Normal k", "Visual j", "Visual k"] {
        assert_eq!(counts.get(id), Some(&1), "{id}");
    }
}

#[test]
fn leader_usage_distinguishes_explorer_from_motion_and_keeps_each_prefix() {
    let mut w = Workspace::new(Document::from_text("one two"));
    keys(&mut w, "e e");
    assert_eq!(
        w.take_usage_delta(),
        UsageCounts::from([("Normal e".into(), 1), ("Normal <Space>e".into(), 1)])
    );
    // Test each side-effecting binding in isolation without running effects.
    for (keys_typed, expected) in [
        (" lg", Some("Normal <Space>lg")),
        (" nb", Some("Normal <Space>nb")),
        (" xs", Some("Normal <Space>xs")),
        ("  t", Some("Normal <Space><Space>t")),
        ("  C", Some("Normal <Space><Space>C")),
        (" xx", None),
        (" pT", None),
        (" bd", None),
    ] {
        let mut w = Workspace::new(Document::from_text("one two"));
        keys(&mut w, keys_typed);
        assert_eq!(
            w.take_usage_delta(),
            expected.into_iter().map(|id| (id.into(), 1)).collect(),
            "{keys_typed:?}"
        );
    }
}

#[test]
fn usage_records_bindings_but_never_their_operands_or_unrecognized_input() {
    let mut w = Workspace::new(Document::from_text("abc xyz xyz"));
    keys(&mut w, "diw\"Zxfr;rλqBq@B@a@@");
    keys(&mut w, "iPRIVATE_TYPED_CONTENT\x1b");
    keys(
        &mut w,
        ":e /private/path\n:NOT_A_COMMAND private-argument\n",
    );
    w.handle(Input::Control('c'));
    keys(&mut w, "/private-pattern\n");
    let counts = w.take_usage_delta();
    for binding in [
        "Normal diw",
        "Normal x",
        "Normal f{char}",
        "Normal ;",
        "Normal r{char}",
        "Normal q{append}",
        "Normal @{slot}",
        "Normal @@",
        ":e",
        "Normal /",
        "Prompt <Enter>",
    ] {
        assert!(
            counts.contains_key(binding),
            "missing {binding}: {counts:?}"
        );
    }
    for id in counts.keys() {
        assert!(!id.to_ascii_lowercase().contains("private"));
        assert!(!id.contains("λ"));
        assert!(!id.contains("NOT_A_COMMAND"));
        assert!(!id.contains("Zx"));
    }
}

#[test]
fn modal_commands_in_prompts_and_picker_bindings_are_counted_too() {
    let mut w = Workspace::new(Document::from_text(""));
    keys(&mut w, ":test\x1b0\x1b");
    keys(&mut w, "s ");
    w.handle(Input::Down);
    w.handle(Input::Control('j'));
    w.handle(Input::Control('c'));
    let counts = w.take_usage_delta();
    for binding in [
        "Insert <Esc>",
        "Normal 0",
        "Prompt <Esc>",
        "Normal s<Space>",
        "Picker <Down>",
        "Picker <C-j>",
        "Picker <C-c>",
    ] {
        assert_eq!(counts.get(binding), Some(&1), "{binding}: {counts:?}");
    }
}
