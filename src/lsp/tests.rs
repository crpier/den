use super::*;
use crate::{
    editing::Input,
    workspace::{Effect, Workspace},
};

fn keys(workspace: &mut Workspace, keys: &str) -> Option<Effect> {
    keys.chars()
        .fold(None, |_, key| workspace.handle(Input::Char(key)))
}

fn definition(workspace: &mut Workspace, target: &Path, line: usize) -> LookupResponse {
    let Some(Effect::Lookup(request)) = keys(workspace, "gd") else {
        panic!("expected gd request")
    };
    let id = request.id;
    let result = resolve(
        target.parent().unwrap().to_owned(),
        Encoding::Utf16,
        &[request.source],
        json!({
            "uri": file_uri(target), "range": {"start": {"line": line,"character": 0}}
        }),
    )
    .map(LookupResult::Targets)
    .map_err(|error| error.to_string());
    LookupResponse { id, result }
}

#[test]
fn js_ts_roots_share_node_workspace_but_exclude_deno_subprojects() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let package = root.join("packages/widget");
    let src = package.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(package.join("tsconfig.json"), "{}").unwrap();
    assert_eq!(js_ts_root(&src).as_deref(), Some(package.as_path()));
    std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
    assert_eq!(js_ts_root(&src).as_deref(), Some(root));
    std::fs::write(root.join("deno.lock"), "").unwrap();
    assert_eq!(js_ts_root(&src).as_deref(), Some(root));
    std::fs::write(package.join("deno.lock"), "").unwrap();
    assert_eq!(js_ts_root(&src), None);
    std::fs::remove_file(package.join("deno.lock")).unwrap();
    std::fs::write(root.join("deno.jsonc"), "{}").unwrap();
    assert_eq!(js_ts_root(&src), None);
    std::fs::write(package.join("package-lock.json"), "{}").unwrap();
    assert_eq!(js_ts_root(&src).as_deref(), Some(package.as_path()));
}

#[test]
fn positions_use_the_negotiated_encoding_and_preserve_crlf_boundaries() {
    let text = Rope::from("a😀界b\r\nz\r\n");
    let cursor = "a😀界".len();
    for (encoding, units) in [
        (Encoding::Utf8, 8),
        (Encoding::Utf16, 4),
        (Encoding::Utf32, 3),
    ] {
        assert_eq!(
            encoding.position(&text, cursor),
            json!({"line": 0, "character": units})
        );
        let line = line_text(&text, 0).unwrap();
        assert_eq!(encoding.byte_column(line, units), Some(cursor));
        assert_eq!(encoding.byte_column(line, 100), Some("a😀界b".len()));
        assert_eq!(
            encoding.position(&text, text.byte_len()),
            json!({"line": 2, "character": 0})
        );
    }
    assert_eq!(
        Encoding::Utf16.byte_column(line_text(&text, 0).unwrap(), 2),
        None
    );
    let file = PathBuf::from(OsStr::from_bytes(b"/tmp/space #\xff.rs"));
    assert_eq!(file_uri(&file), "file:///tmp/space%20%23%FF.rs");
    assert_eq!(uri_path(&file_uri(&file)), Some(file));
    assert!(uri_path("file://remote/tmp/file.rs").is_none());
    assert!(uri_path("file:///tmp/%00.rs").is_none());
}

#[test]
fn late_replies_and_canceled_opens_do_not_consume_or_create_origins() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rs");
    let target = dir.path().join("target.rs");
    std::fs::write(&source, "source\ncall").unwrap();
    std::fs::write(&target, "target").unwrap();
    let mut workspace = Workspace::open(&source).unwrap();
    let reply = definition(&mut workspace, &target, 0);
    keys(&mut workspace, "j");
    assert!(workspace.finish_lookup(reply).is_none());
    assert!(workspace.picker().is_none());
    let reply = definition(&mut workspace, &target, 0);
    let Some(Effect::Open(open)) = workspace.finish_lookup(reply) else {
        panic!("expected target open")
    };
    keys(&mut workspace, "k");
    workspace.finish_open(open.read(None));
    assert_eq!(
        workspace.document.path(),
        Some(source.canonicalize().unwrap().as_path())
    );
    workspace.handle(Input::Control('t'));
    assert_eq!(workspace.message, "No earlier definition jump");
    workspace.handle(Input::Control('o'));
    assert_eq!(workspace.message, "No older jump");
}

#[test]
fn new_lookup_bindings_count_individually_and_reject_late_results() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rs");
    std::fs::write(&source, "use crate::Item;\nfn main() {}\n").unwrap();
    let mut workspace = Workspace::open(&source).unwrap();
    for (binding, kind) in [
        ("grr", LookupKind::References),
        ("gri", LookupKind::Implementations),
        ("grs", LookupKind::Symbols),
    ] {
        let Some(Effect::Lookup(request)) = keys(&mut workspace, binding) else {
            panic!("missing {binding}")
        };
        assert_eq!(request.kind, kind);
        workspace.handle(Input::Escape);
        let target = LookupTarget::new(
            request.source.path.clone(),
            "target".into(),
            &request.source.text,
            Some(request.source.revision),
            1,
            0,
        );
        assert!(
            workspace
                .finish_lookup(LookupResponse {
                    id: request.id,
                    result: Ok(LookupResult::Targets(vec![target]))
                })
                .is_none()
        );
        assert!(workspace.picker().is_none());
        assert_eq!(workspace.cursor_line(), 0);
    }
    let counts = workspace.take_usage_delta();
    for label in ["Normal grr", "Normal gri", "Normal grs"] {
        assert_eq!(counts[label], 1);
    }
}

#[test]
fn explicit_hover_scrolls_and_closes_without_jumping_or_showing_a_late_reply() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rs");
    std::fs::write(&source, "symbol();\nother();\n").unwrap();
    let mut workspace = Workspace::open(&source).unwrap();
    for late in [true, false] {
        let Some(Effect::Lookup(request)) = keys(&mut workspace, "K") else {
            panic!("missing K request")
        };
        assert_eq!(request.kind, LookupKind::Hover);
        if late {
            keys(&mut workspace, "j");
        }
        let result = LookupResult::Hover("fn symbol()".into());
        assert!(
            workspace
                .finish_lookup(LookupResponse {
                    id: request.id,
                    result: Ok(result)
                })
                .is_none()
        );
        if late {
            assert!(workspace.preview().is_none());
            keys(&mut workspace, "k");
        } else {
            let preview = workspace.preview().unwrap();
            assert!(
                matches!(&preview.content, crate::workspace::PreviewContent::Symbol(text) if text == "fn symbol()")
            );
            assert!(!preview.cursor.focused);
            assert!(workspace.handle(Input::Char('K')).is_none());
            assert!(workspace.preview().unwrap().cursor.focused);
            workspace.handle(Input::Down);
            assert_eq!(workspace.cursor_line(), 0);
            workspace.handle(Input::Escape);
            assert!(workspace.preview().is_none());
            assert_eq!(workspace.cursor_line(), 0);
        }
    }
    assert_eq!(workspace.take_usage_delta()["Normal K"], 2);
}

#[test]
fn split_panes_can_return_independently_and_origins_track_edits() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.rs");
    std::fs::write(&source, "start\ncall\n\ndefinition").unwrap();
    let mut workspace = Workspace::open(&source).unwrap();
    keys(&mut workspace, "j");
    let reply = definition(&mut workspace, &source, 3);
    let Some(Effect::Open(open)) = workspace.finish_lookup(reply) else {
        panic!("expected target open")
    };
    workspace.finish_open(open.read(None));
    assert_eq!(workspace.cursor_line(), 3);
    keys(&mut workspace, ":split");
    workspace.handle(Input::Enter);
    assert_eq!(workspace.pane_count(), 2);
    let new_pane = workspace.active_pane();
    workspace.handle(Input::Control('t'));
    assert_eq!(workspace.cursor_line(), 1);
    keys(&mut workspace, "ggOinserted");
    workspace.handle(Input::Escape);
    workspace.handle(Input::Control('w'));
    keys(&mut workspace, "k");
    assert_ne!(workspace.active_pane(), new_pane);
    workspace.handle(Input::Control('t'));
    assert_eq!(workspace.cursor_line(), 2);
    workspace.handle(Input::Control('t'));
    assert_eq!(workspace.message, "No earlier definition jump");
}
