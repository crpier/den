use den::{
    document::Document,
    editing::{Input, Mode},
    workspace::{Effect, OpenDocument, Workspace},
};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
};

fn serve(response: Vec<u8>) -> (String, JoinHandle<String>) {
    let (base, thread) = serve_many(vec![response]);
    (format!("{base}/agent.ts?raw=1"), thread)
}

fn serve_many(responses: Vec<Vec<u8>>) -> (String, JoinHandle<String>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let thread = thread::spawn(move || {
        let mut requests = String::new();
        for response in responses {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            reader.read_line(&mut requests).unwrap();
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            stream.write_all(&response).unwrap();
        }
        requests
    });
    (base, thread)
}

fn ok(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

async fn follow(w: &mut Workspace, command: &str) {
    let Some(Effect::Open(request)) = keys(w, command) else {
        panic!("expected a web follow: {}", w.message)
    };
    assert!(w.command_opening());
    let reply = request.load(None).await;
    assert!(reply.is_ok());
    w.finish_open(reply);
}

fn keys(w: &mut Workspace, text: &str) -> Option<Effect> {
    let mut effect = None;
    for c in text.chars() {
        assert!(effect.is_none());
        effect = w.handle(if c == '\n' {
            Input::Enter
        } else {
            Input::Char(c)
        });
    }
    effect
}

fn open(w: &mut Workspace, url: &str) -> OpenDocument {
    let Some(Effect::Open(request)) = keys(w, &format!(":e {url}\n")) else {
        panic!("expected a web open: {}", w.message);
    };
    request
}

#[tokio::test]
async fn edit_url_lands_a_read_only_document_without_a_local_file() {
    let body = "export const line = '世界';\r\nexport type One = 1;";
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (url, server) = serve(response.into_bytes());
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local.txt");
    std::fs::write(&local, "local").unwrap();
    let mut w = Workspace::open(&local).unwrap();
    let request = open(&mut w, &format!("{url}#ignored"));
    assert_eq!(w.document.snapshot().to_string(), "local");
    w.finish_open(request.load(Some(dir.path().join("history"))).await);
    assert_eq!(server.join().unwrap(), "GET /agent.ts?raw=1 HTTP/1.1\r\n");
    assert_eq!(w.document.snapshot().to_string(), body, "{}", w.message);
    assert!(w.document.path().is_none());
    assert!(w.lsp_sources().is_empty());
    let web = w.active_document_id();
    for command in ["i", "dd", "p", ":w\n", ":e!\n"] {
        assert!(keys(&mut w, command).is_none());
        assert_eq!(w.modal.mode(), Mode::Normal);
        assert_eq!(w.message, "Web documents are read-only");
    }
    assert_eq!(w.document.snapshot().to_string(), body);
    assert!(!w.document.is_dirty());
    assert!(keys(&mut w, "jyy").is_none());
    assert_eq!(w.cursor_line(), 1);
    assert!(w.handle(Input::Control('o')).is_none());
    assert_eq!(w.document.path(), Some(local.as_path()));
    assert!(keys(&mut w, &format!(":e {url}\n")).is_none());
    assert_eq!(w.active_document_id(), web);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[tokio::test]
async fn edit_refetches_in_place_and_failed_refresh_preserves_the_snapshot() {
    let (base, server) = serve_many(vec![
        ok("first\nsecond\nthird"),
        b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ok("longer first\nupdated\nthird"),
    ]);
    let mut w = Workspace::new(Document::from_text("source"));
    let request = open(&mut w, &format!("{base}/example?raw=1"));
    w.finish_open(request.load(None).await);
    let id = w.active_document_id();
    keys(&mut w, "j2l");
    let position = (w.view.cursor, w.view.top_line);
    let revision = w.document.revision();
    let Some(Effect::Open(request)) = keys(&mut w, ":e\n") else {
        panic!("expected refresh: {}", w.message)
    };
    assert!(w.command_opening());
    w.finish_open(request.load(None).await);
    assert!(w.message.contains("HTTP 503"), "{}", w.message);
    assert_eq!(w.document.snapshot().to_string(), "first\nsecond\nthird");
    assert_eq!(w.document.revision(), revision);
    assert_eq!((w.view.cursor, w.view.top_line), position);
    follow(&mut w, ":edit\n").await;
    assert_eq!(w.active_document_id(), id);
    assert!(w.document.revision() > revision);
    assert_eq!(
        w.document.snapshot().to_string(),
        "longer first\nupdated\nthird"
    );
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 2));
    assert_eq!(
        server.join().unwrap(),
        "GET /example?raw=1 HTTP/1.1\r\n".repeat(3)
    );
}

#[tokio::test]
async fn canceled_web_reader_refresh_does_not_replace_text_or_move_the_caret() {
    let (base, server) = serve_many(vec![
        ok("# Original\n\nRead here"),
        ok("# Reader\n\nRead here"),
        ok("# Canceled"),
        ok("# Refreshed"),
    ]);
    let mut w = Workspace::new(Document::from_text(&format!("{base}/example.md")));
    follow(&mut w, "gf").await;
    let Some(Effect::Open(render)) = keys(&mut w, " m") else {
        panic!("expected web reader")
    };
    w.finish_open(render.load(None).await);
    keys(&mut w, "G2l");
    let id = w.active_document_id();
    let cursor = w.view.cursor;
    let Some(Effect::Open(request)) = keys(&mut w, ":e\n") else {
        panic!("expected web reader refresh")
    };
    w.handle(Input::Escape);
    w.finish_open(request.load(None).await);
    assert_eq!(w.view.cursor, cursor);
    assert_eq!(w.document.snapshot().to_string(), "Reader\n\nRead here");
    follow(&mut w, ":e\n").await;
    assert_eq!(w.active_document_id(), id);
    assert_eq!(w.document.snapshot().to_string(), "Refreshed");
    server.join().unwrap();
}

#[tokio::test]
async fn follows_plain_urls_and_gf_with_line_uses_the_link_fragment() {
    let (base, server) = serve_many(vec![ok("first\nsecond\nthird")]);
    let mut w = Workspace::new(Document::from_text(&format!(
        "({base}/code.txt?raw=1#L2-L3)."
    )));
    let source = w.active_document_id();
    follow(&mut w, "gF").await;
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 0));
    assert_eq!(w.document.snapshot().to_string(), "first\nsecond\nthird");
    assert_eq!(server.join().unwrap(), "GET /code.txt?raw=1 HTTP/1.1\r\n");
    w.handle(Input::Control('o'));
    assert_eq!(w.active_document_id(), source);
    assert_eq!(w.view.cursor, 0);
}

#[tokio::test]
async fn rendered_markdown_follows_remote_markdown_and_resolves_links_relative_to_it() {
    let remote_markdown = "# Remote heading\n\n[Second line](code.txt#L2)";
    let (base, server) = serve_many(vec![
        ok(remote_markdown),
        ok("first\nsecond\nthird"),
        ok(remote_markdown),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.md");
    std::fs::write(&source, format!("[Remote](<{base}/guide/notes.md?raw=1>)")).unwrap();
    let mut w = Workspace::open(&source).unwrap();
    let Some(Effect::Open(render)) = keys(&mut w, " m") else {
        panic!("expected local reader")
    };
    w.finish_open(render.read(None));
    follow(&mut w, "gf").await;
    assert_eq!(
        w.document.snapshot().to_string(),
        "Remote heading\n\nSecond line"
    );
    assert!(keys(&mut w, "x").is_none());
    assert_eq!(w.message, "Rendered Markdown is read-only");
    assert!(w.git_snapshot().is_none());
    assert!(keys(&mut w, "]c").is_none());
    assert_eq!(w.cursor_line(), 0);
    let reader = w.active_document_id();
    keys(&mut w, "3G");
    follow(&mut w, "gF").await;
    assert_eq!((w.cursor_line(), w.cursor_column()), (1, 0));
    w.handle(Input::Control('o'));
    assert_eq!(w.active_document_id(), reader);
    let Some(Effect::Open(source)) = keys(&mut w, " m") else {
        panic!("expected remote source")
    };
    w.finish_open(source.load(None).await);
    assert_eq!(w.document.snapshot().to_string(), remote_markdown);
    assert_eq!(
        server.join().unwrap(),
        "GET /guide/notes.md?raw=1 HTTP/1.1\r\nGET /guide/code.txt HTTP/1.1\r\nGET /guide/notes.md?raw=1 HTTP/1.1\r\n"
    );
}

#[tokio::test]
async fn rendered_web_fragments_and_footnotes_jump_without_refetching() {
    let (base, server) = serve_many(vec![ok(
        "An h2 header\n------------\n\n[Section](#an-h2-header) and a note[^1].\n\n[^1]: Footnote text.",
    )]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("start.md");
    std::fs::write(&path, format!("[Remote]({base}/sample.md)")).unwrap();
    let mut w = Workspace::open(&path).unwrap();
    let Some(Effect::Open(render)) = keys(&mut w, " m") else {
        panic!("expected local reader")
    };
    w.finish_open(render.read(None));
    follow(&mut w, "gf").await;
    let reader = w.active_document_id();
    keys(&mut w, "3G");
    assert!(keys(&mut w, "gf").is_none());
    assert_eq!((w.active_document_id(), w.cursor_line()), (reader, 0));
    w.handle(Input::Control('o'));
    assert_eq!(w.cursor_line(), 2);
    keys(&mut w, "18l");
    assert!(keys(&mut w, "gf").is_none());
    assert_eq!((w.active_document_id(), w.cursor_line()), (reader, 4));
    assert_eq!(server.join().unwrap(), "GET /sample.md HTTP/1.1\r\n");
}

#[tokio::test]
async fn a_failed_or_canceled_open_leaves_the_current_buffer_alone() {
    for (response, cancel, message) in [
        (
            &b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"[..],
            false,
            "HTTP 404",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n\xff",
            false,
            "not UTF-8 text",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 2097153\r\n\r\n",
            false,
            "exceeds 2 MiB",
        ),
        (
            b"HTTP/1.1 302 Found\r\nLocation: file:///etc/hosts\r\nContent-Length: 0\r\n\r\n",
            false,
            "Web request failed",
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n",
            true,
            "Open canceled",
        ),
    ] {
        let (url, server) = serve(response.to_vec());
        let mut w = Workspace::new(Document::from_text("keep me"));
        let request = open(&mut w, &url);
        if cancel {
            w.handle(Input::Escape);
        }
        w.finish_open(request.load(None).await);
        server.join().unwrap();
        assert!(w.message.contains(message), "{}", w.message);
        assert_eq!(w.document.snapshot().to_string(), "keep me");
    }
}
