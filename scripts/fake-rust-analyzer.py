"""Scripted stdio peer for the LSP terminal tests, not a Rust parser."""
from itertools import chain
import json
from pathlib import Path
import sys
import threading
import time


wire = threading.Lock()


def send(**value):
    body = json.dumps({"jsonrpc": "2.0", **value}).encode()
    with wire:
        sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        sys.stdout.buffer.flush()


def progress(token, kind, **value):
    send(method="$/progress", params={"token": token, "value": {"kind": kind, **value}})


def location(path, line, character):
    position = {"line": line, "character": character}
    return {"uri": path.as_uri(), "range": {"start": position, "end": position}}


def messages():
    while header := sys.stdin.buffer.readline():
        assert header.startswith(b"Content-Length: "), header
        assert sys.stdin.buffer.readline() == b"\r\n"
        yield json.loads(sys.stdin.buffer.read(int(header.split(b":")[1])))


def semantic_fixture(root):
    source = root / "src/main.rs"
    text = None
    count = 0
    held = canceled = None
    refresh_acknowledged = False
    inbox = messages()
    while (message := next(inbox, None)) is not None:
        method, params, request = message.get("method"), message.get("params"), message.get("id")
        if method == "initialize":
            capabilities = params["capabilities"]
            capability = capabilities["textDocument"]["semanticTokens"]
            assert capability["requests"]["full"] and capability["augmentsSyntaxTokens"]
            assert capabilities["workspace"]["semanticTokens"]["refreshSupport"]
            assert capabilities["window"]["workDoneProgress"]
            send(id=request, result={"capabilities": {
                "definitionProvider": True, "textDocumentSync": 1,
                "semanticTokensProvider": {"full": True, "legend": {
                    "tokenTypes": ["parameter", "property", "enumMember"], "tokenModifiers": [],
                }},
            }})
        elif method == "initialized":
            send(method="experimental/serverStatus", params={"quiescent": False, "health": "ok"})
            send(id="create-work", method="window/workDoneProgress/create", params={"token": 1})
            deferred = []
            for incoming in inbox:
                if incoming.get("id") == "create-work":
                    assert incoming["result"] is None
                    break
                deferred.append(incoming)
            inbox = chain(deferred, inbox)
            progress(1, "begin", title="Indexing", percentage=10)
            progress("metadata", "begin", title="Fetching metadata")
        elif method == "textDocument/didOpen":
            assert params["textDocument"]["uri"] == source.as_uri()
            text = params["textDocument"]["text"]
        elif method == "textDocument/didChange":
            text = params["contentChanges"][0]["text"]
        elif method == "textDocument/semanticTokens/full":
            count += 1
            assert params["textDocument"]["uri"] == source.as_uri()
            column = text.index("thing")
            if count == 1:
                (root / "first-token-request").touch()
                deadline = time.monotonic() + 1.8
                while not (root / "release-tokens").exists():
                    assert time.monotonic() < deadline
                    time.sleep(0.01)
                progress(1, "report", percentage=42, message="Scanning roots")
                progress("metadata", "end")
                send(id=request, result={"data": [0, column, 5, 0, 0]})
                deadline = time.monotonic() + 5
                while not (root / "finish-indexing").exists():
                    assert time.monotonic() < deadline
                    time.sleep(0.01)
                progress(1, "end")
            elif count == 2:
                assert text.startswith("  fn"), text
                held = request
                (root / "held-token-request").touch()
            elif count == 3:
                send(id=request, result={"data": [0, column, 5, 1, 0]})
                deadline = time.monotonic() + 8
                while not (root / "refresh-now").exists():
                    assert time.monotonic() < deadline
                    time.sleep(0.01)
                progress("build", "begin", title="Building crate graph")
                send(id="refresh-tokens", method="workspace/semanticTokens/refresh")
            elif count == 4:
                assert text.startswith("  fn") and refresh_acknowledged
                # Simulate a busy workspace taking longer than the old timeout.
                time.sleep(2.2)
                progress("build", "end")
                send(id=request, result={"data": [0, column, 5, 2, 0]})
            elif count == 5:
                assert text.startswith("    fn")
                held = request
                (root / "held-stale-revision").touch()
            else:
                assert count == 6 and text.startswith("      fn") and canceled == held
                send(id=held, result={"data": [0, column - 2, 5, 1, 0]})
                send(id=request, result={"data": [0, column, 5, 0, 0]})
        elif method is None and request == "refresh-tokens":
            assert "result" in message and message["result"] is None
            refresh_acknowledged = True
        elif method == "$/cancelRequest":
            canceled = params["id"]
            assert canceled == held
            # Only navigation waits for readiness. Both token requests ran before this.
            send(method="experimental/serverStatus", params={"quiescent": True, "health": "ok"})
        elif method == "textDocument/definition":
            assert held and canceled == held, "gd did not preempt the outstanding token request"
            send(id=held, result={"data": [0, text.index("thing"), 5, 2, 0]})
            send(id=request, result=location(source, 1, 3))
        elif method == "shutdown":
            assert count == 6 and canceled == held and refresh_acknowledged
            send(id=request, result=None)
        elif method == "exit":
            (root / "semantic-stopped").touch()
            return
        else:
            raise AssertionError(message)


def diagnostic_fixture(root):
    uri = (root / "src/main.rs").as_uri()

    def issue(line, start, end, severity, message):
        return {**location(root / "src/main.rs", line, start), "range": {
            "start": {"line": line, "character": start}, "end": {"line": line, "character": end},
        }, "source": "rustc", "severity": severity, "message": message}

    def publish(version, diagnostics, path=uri):
        send(method="textDocument/publishDiagnostics", params={"uri": path, "version": version,
                                                               "diagnostics": diagnostics})

    def wait_for(name):
        deadline = time.monotonic() + 6
        while not (root / name).exists():
            assert time.monotonic() < deadline, name
            time.sleep(0.01)

    for message in messages():
        method, params, request = message.get("method"), message.get("params"), message.get("id")
        if method == "initialize":
            assert params["capabilities"]["textDocument"]["publishDiagnostics"]["versionSupport"]
            send(id=request, result={"capabilities": {"definitionProvider": True, "textDocumentSync": 1}})
        elif method == "initialized":
            pass
        elif method == "textDocument/didOpen":
            document = params["textDocument"]
            assert document["uri"] == uri
            multiline = "unexpected emoji\nsecond line of detail\n" + "\n".join(f"additional context {i}" for i in range(12))
            publish(document["version"], [issue(0, 3, 5, 2, "warning on same range"),
                                            issue(0, 3, 5, 1, multiline),
                                            issue(0, 4, 5, 1, "bad surrogate position"),
                                            issue(2, 4, 5, 2, "another issue")])
        elif method == "textDocument/didChange":
            version = params["textDocument"]["version"]
            assert params["contentChanges"][0]["text"].startswith("// 😀 prefix!")
            publish(version - 1, [issue(0, 3, 5, 1, "STALE ISSUE")])
            publish(version, [issue(0, 3, 5, 1, "WRONG DOCUMENT")], (root / "stranger.rs").as_uri())
            (root / "stale-sent").touch()
            wait_for("publish-current")
            publish(version, [issue(0, 3, 5, 2, "current revision warning")])
            wait_for("clear-diagnostics")
            publish(version, [])
        elif method == "shutdown":
            send(id=request, result=None)
        elif method == "exit":
            (root / "diagnostic-stopped").touch()
            return
        else:
            raise AssertionError(message)


def startup_completion_fixture(root):
    ready = threading.Event()
    text = ""

    def publish_ready():
        while not (root / "release-startup").exists():
            time.sleep(0.01)
        ready.set()
        send(method="experimental/serverStatus", params={"quiescent": True, "health": "ok"})
        # A second notification must not reopen or retrigger the same completion.
        send(method="experimental/serverStatus", params={"quiescent": True, "health": "ok"})
        (root / "status-sent").touch()

    for message in messages():
        method, params, request = message.get("method"), message.get("params"), message.get("id")
        if method == "initialize":
            send(id=request, result={"capabilities": {"definitionProvider": True, "textDocumentSync": 1,
                                                     "completionProvider": {"triggerCharacters": ["."]}}})
        elif method == "initialized":
            send(method="experimental/serverStatus", params={"quiescent": False, "health": "ok"})
            threading.Thread(target=publish_ready, daemon=True).start()
        elif method == "textDocument/didOpen":
            text = params["textDocument"]["text"]
        elif method == "textDocument/didChange":
            text = params["contentChanges"][0]["text"]
        elif method == "textDocument/completion":
            prefix = text.splitlines()[2].strip().removeprefix("items.")
            assert prefix in ("", "p")
            assert params["position"] == {"line": 2, "character": 10 + len(prefix)}
            is_ready = ready.is_set()
            items = []
            if is_ready and not (root / "empty-after-ready").exists():
                items = [{"label": "push", "kind": 2, "detail": "ready at startup"}]
            send(id=request, result=items)
            with (root / "startup-requests").open("a") as log:
                log.write(f"{'ready' if is_ready else 'early'}:{prefix}\n")
        elif method == "$/cancelRequest":
            pass
        elif method == "shutdown":
            send(id=request, result=None)
        elif method == "exit":
            return
        else:
            raise AssertionError(message)


def completion_fixture(root):
    path = root / "src/main.rs"
    held = None
    held_resolve = None
    source = ""

    for message in messages():
        method, params, request = message.get("method"), message.get("params"), message.get("id")
        if method == "initialize":
            cap = params["capabilities"]["textDocument"]["completion"]
            assert cap["contextSupport"] and cap["completionItem"]["snippetSupport"]
            assert "additionalTextEdits" in cap["completionItem"]["resolveSupport"]["properties"]
            send(id=request, result={"capabilities": {"definitionProvider": True, "textDocumentSync": 1,
                                                     "completionProvider": {"triggerCharacters": [".", ":"], "resolveProvider": True}}})
        elif method == "initialized":
            send(method="experimental/serverStatus", params={"quiescent": True, "health": "ok"})
        elif method == "textDocument/didOpen":
            source = params["textDocument"]["text"]
        elif method == "textDocument/didChange":
            source = params["contentChanges"][0]["text"]
        elif method == "textDocument/completion":
            position = params["position"]
            line = source.splitlines()[3]
            assert params["textDocument"]["uri"] == path.as_uri()
            if not line.endswith((".", ".pu", ".pus", ".ca", " HashM")):
                send(id=request, result=None)
                continue
            assert position == {"line": 3, "character": len(line.encode("utf-16-le")) // 2}
            assert position["character"] < len(line.encode("utf-8"))
            if line.endswith("."):
                assert params["context"] == {"triggerKind": 2, "triggerCharacter": "."}
                held = request
                (root / ("hold-gd" if "items.push." in line else "hold-completion")).touch()
            elif line.endswith(".pu"):
                assert params["context"] == {"triggerKind": 1}
                edit = {"range": {"start": {**position, "character": position["character"] - 2}, "end": position}, "newText": "push"}
                send(id=request, result={"isIncomplete": False, "items": [
                    {"label": "push", "kind": 2, "textEdit": edit, "detail": "fn(&mut self, T)"},
                    {"label": "pump", "kind": 2, "textEdit": {**edit, "newText": "pump"}},
                    {"label": "push_snippet", "kind": 2, "insertTextFormat": 2, "insertText": "push(${1|a,b|})"},
                    {"label": "push_import", "kind": 2, "additionalTextEdits": [edit]},
                    {"label": "push_invalid", "kind": 2, "textEdit": {**edit, "range": {**edit["range"], "end": {**position, "character": 7}}}},
                ]})
            elif line.endswith(".pus"):
                held = request
                (root / "hold-refilter").touch()
            elif line.endswith(".ca"):
                send(id=request, result=[{
                    "label": "call(…)", "filterText": "call", "kind": 2, "insertTextFormat": 2,
                    "insertText": "call(${1:first}, ${2:count})$0", "detail": "fn(&self, i32, usize)",
                    "documentation": {"kind": "plaintext", "value": "Run the call with a count.\n" + "\n".join(f"Details {i}" for i in range(1, 12))},
                }])
            elif line.endswith(" HashM"):
                send(id=request, result=[{"label": "HashMap", "kind": 22, "data": {"symbol": "HashMap"},
                                          "labelDetails": {"detail": "(use std::collections::HashMap)"},
                                          "textEdit": {"range": {"start": {**position, "character": position["character"] - 5},
                                                                  "end": position}, "newText": "HashMap"}}])
        elif method == "completionItem/resolve":
            assert params["data"] == {"symbol": "HashMap"}
            at = {"line": 1, "character": 0}
            resolved = {**params, "additionalTextEdits": [
                {"range": {"start": at, "end": at}, "newText": "use std::collections::HashMap;\n\n"}
            ]}
            if (root / "resolve-held").exists():
                send(id=request, result=resolved)
            else:
                held_resolve = (request, resolved)
                (root / "resolve-held").touch()
        elif method == "$/cancelRequest":
            if held_resolve is not None and params["id"] == held_resolve[0]:
                send(id=held_resolve[0], result=held_resolve[1])
                held_resolve = None
                (root / "resolve-canceled").touch()
            if params["id"] == held:
                # A misbehaving server can reply after cancellation. Never display this obsolete item.
                send(id=held, result=[{"label": "STALE_METHOD", "kind": 2}])
                held = None
                with (root / "completion-canceled").open("a") as log:
                    log.write("canceled\n")
        elif method == "textDocument/definition":
            assert held is None
            send(id=request, result=location(path, 1, 3))
        elif method == "shutdown":
            send(id=request, result=None)
        elif method == "exit":
            (root / "completion-stopped").touch()
            return
        else:
            raise AssertionError(message)


def project_fixture(root):
    source = root / "src/main.rs"
    latest = None
    for message in messages():
        method, params, request = message.get("method"), message.get("params"), message.get("id")
        if method == "initialize":
            assert params["rootUri"] == root.as_uri()
            with (root / "starts").open("a") as log:
                log.write("started\n")
            send(id=request, result={"capabilities": {
                "definitionProvider": True, "hoverProvider": True, "textDocumentSync": 1,
            }})
        elif method == "initialized":
            send(method="experimental/serverStatus", params={"quiescent": True})
        elif method in ("textDocument/didOpen", "textDocument/didChange"):
            doc = params["textDocument"]
            assert doc["uri"] == source.as_uri()
            latest = doc["text"] if method.endswith("didOpen") else params["contentChanges"][0]["text"]
        elif method == "textDocument/hover":
            assert params["textDocument"]["uri"] == source.as_uri() and latest is not None
            send(id=request, result={"contents": f"Hover from {root.name}: {latest.strip()}"})
        elif method == "shutdown":
            send(id=request, result=None)
        elif method == "exit":
            (root / "stopped").touch()
            return
        else:
            raise AssertionError(message)


def occurrence_fixture(root):
    from lsp_occurrences import RINGS, SOURCE

    uri = (root / "src/main.rs").as_uri()
    expected = SOURCE.replace("/*😀*/ 0", "/*😀*/ value").replace("\n", "\r\n")
    rings = [tuple((row - 1, col - 1) for row, col in ring) for ring in RINGS]

    def hit(line, col):
        item = location(root / "src/main.rs", line, col)
        item["range"]["end"] = {"line": line, "character": col + 5}
        return item

    held = {}
    text = None
    first_reference = True

    def quiescent(value):
        send(method="experimental/serverStatus", params={"quiescent": value, "health": "ok"})

    for message in messages():
        method, params, request = message.get("method"), message.get("params"), message.get("id")
        if method == "initialize":
            send(id=request, result={"capabilities": {
                "definitionProvider": True, "referencesProvider": True, "hoverProvider": True,
                "textDocumentSync": 1,
            }})
        elif method == "initialized":
            quiescent(True)
        elif method == "textDocument/didOpen":
            assert params["textDocument"]["uri"] == uri
            text = params["textDocument"]["text"]
        elif method == "textDocument/didChange":
            text = params["contentChanges"][0]["text"]
        elif method == "textDocument/hover":
            # After startup, readiness gates idle previews, not explicit jumps.
            quiescent(True)
            send(id=request, result=None)
        elif method == "textDocument/references":
            if first_reference:
                first_reference = False
                quiescent(False)
            assert params["context"] == {"includeDeclaration": True}
            assert params["textDocument"]["uri"] == uri
            pos = params["position"]
            point = (pos["line"], pos["character"])
            ring = next((ring for ring in rings if point in ring), None)
            if ring is None or text != expected:
                send(id=request, result=None)
                continue
            result = [hit(*point) for point in reversed(ring)]
            result += [result[0], {"uri": "file:///not-opened.rs", "range": "ignored"}]
            control = root / "occurrence-control"
            mode = control.read_text() if control.exists() else ""
            if mode:
                control.unlink()
            if mode.startswith("hold-"):
                held[request] = (mode, result)
                (root / mode).touch()
                continue
            if mode == "malformed":
                result += [hit(11, 15)]  # Middle of the emoji's UTF-16 surrogate pair.
            if mode == "unanchored":
                result = [hit(*point) for point in ring if point != (pos["line"], pos["character"])]
            send(id=request, result=result)
            if mode:
                (root / mode).touch()
        elif method == "$/cancelRequest":
            # A normal reply can cross its cancellation on the wire. Only a
            # deliberately held request needs a late reply and a test marker.
            canceled = held.pop(params["id"], None)
            if canceled is not None:
                mode, result = canceled
                if mode == "hold-idle":
                    quiescent(False)
                send(id=params["id"], result=result)
                (root / f"canceled-{mode}").touch()
        elif method == "shutdown":
            send(id=request, result=None)
        elif method == "exit":
            return
        else:
            raise AssertionError(message)


root = Path.cwd().resolve()
if root.name.startswith("den-occurrences-"):
    occurrence_fixture(root)
    sys.exit(0)
if sys.argv[1:] == ["--project-pool"]:
    project_fixture(root)
    sys.exit()

if sys.argv[1:] == ["--semantic"]:
    semantic_fixture(root)
    sys.exit()

if sys.argv[1:] == ["--diagnostics"]:
    diagnostic_fixture(root)
    sys.exit()

if sys.argv[1:] == ["--completion"]:
    completion_fixture(root)
    sys.exit()

if sys.argv[1:] == ["--startup-completion"]:
    startup_completion_fixture(root)
    sys.exit()

first = root / "member/src/first #π.rs"
second = root / "member/src/second.rs"
main = root / "member/src/main.rs"
opened = {}
changes = {}
configured = False
lookup_counts = {}
held_outline = None
for message in messages():
    method, parameters = message.get("method"), message.get("params")
    request = message.get("id")
    if method == "initialize":
        assert parameters["rootUri"] == root.as_uri()
        assert (root / "member/Cargo.toml").is_file(), root
        send(id=request, result={"capabilities": {
            "definitionProvider": True, "referencesProvider": True, "implementationProvider": {},
            "documentSymbolProvider": True, "hoverProvider": True, "textDocumentSync": {"openClose": True, "change": 2},
        }})
    elif method == "initialized":
        send(method="experimental/serverStatus", params={"quiescent": False, "health": "ok"})
        send(id="config", method="workspace/configuration", params={"items": [{"section": "rust-analyzer"}]})
    elif request == "config":
        assert message["result"] == [None]
        configured = True
        send(method="experimental/serverStatus", params={"quiescent": True, "health": "ok"})
        (root / "initialized").touch()
    elif method == "textDocument/didOpen":
        document = parameters["textDocument"]
        assert document["uri"] not in opened
        assert document["languageId"] == "rust" and document["version"] >= 1
        changes[document["uri"]] = document["version"]
        opened[document["uri"]] = document["text"]
    elif method == "textDocument/didChange":
        document = parameters["textDocument"]
        uri = document["uri"]
        change, = parameters["contentChanges"]
        previous = opened[uri].split("\n")
        assert change["range"] == {
            "start": {"line": 0, "character": 0},
            "end": {"line": len(previous) - 1, "character": len(previous[-1].encode("utf-16-le")) // 2},
        }
        assert document["version"] > changes[uri]
        changes[uri] = document["version"]
        opened[uri] = change["text"]
    elif method == "textDocument/definition":
        assert configured
        assert parameters["textDocument"]["uri"] == main.as_uri()
        position = parameters["position"]
        line = position["line"]
        count = lookup_counts[line] = lookup_counts.get(line, 0) + 1
        if line == 0:
            assert position["character"] == 7, position
            assert "abc();" in opened[main.as_uri()]
            assert "first_unsaved" in opened[first.as_uri()]
            assert "first_unsaved" not in first.read_text()
            result = [location(first, 0, 7)] * 2  # Deduplicate for direct jump.
        elif line == 1:
            assert "!first_unsaved" in opened[first.as_uri()]
            assert changes[first.as_uri()] > 1
            target = location(second, 1, 3)
            link = {"targetUri": target["uri"], "targetSelectionRange": target["range"],
                    "targetRange": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 12}}}
            result = [location(first, 0, 7), link]
        elif line == 2:
            (root / "pending").touch()
            deadline = time.monotonic() + 6
            while not (root / "release").exists():
                assert time.monotonic() < deadline, "test failed to release delayed reply"
                time.sleep(0.01)
            result = location(second, 1, 3)
        else:
            result = None
        send(id=request, result=result)
    elif method == "textDocument/references":
        if parameters["context"] == {"includeDeclaration": True}:
            send(id=request, result=None)  # This fixture only specifies picker results.
            continue
        assert parameters == {"textDocument": {"uri": main.as_uri()},
                              "position": {"line": 0, "character": 7}, "context": {"includeDeclaration": False}}
        assert "!first_unsaved" in opened[first.as_uri()]
        send(id=request, result=[location(first, 0, 7)])
    elif method == "textDocument/implementation":
        assert parameters == {"textDocument": {"uri": main.as_uri()}, "position": {"line": 0, "character": 7}}
        target = location(second, 1, 3)
        send(id=request, result=[{"targetUri": target["uri"], "targetSelectionRange": target["range"], "targetRange": target["range"]}])
    elif method == "textDocument/documentSymbol":
        uri = parameters["textDocument"]["uri"]
        assert uri in opened
        if uri != main.as_uri():
            send(id=request, result=[])
        elif held_outline is None:
            held_outline = request
            (root / "held-outline").touch()
        else:
            def span(start, end):
                return {"start": {"line": start, "character": 0}, "end": {"line": end, "character": 0}}

            send(id=request, result=[{"name": "fixture", "kind": 2, "range": span(0, 3),
                "selectionRange": location(main, 0, 7)["range"], "children": [
                {"name": "delayed", "kind": 6, "range": span(2, 3), "selectionRange": location(main, 2, 0)["range"]}]}])
    elif method == "$/cancelRequest":
        if parameters["id"] == held_outline:
            (root / "canceled-outline").touch()
            send(id=held_outline, result=[{"name": "stale-outline", "kind": 2,
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 3, "character": 0}},
                "selectionRange": location(main, 0, 7)["range"]}])
    elif method == "textDocument/hover":
        assert parameters == {"textDocument": {"uri": main.as_uri()}, "position": {"line": 2, "character": 0}}
        send(id=request, result={"contents": {"kind": "markdown", "value": "```rust\nfn delayed()\n```\n\nWait for a result."}})
    elif method == "shutdown":
        assert lookup_counts == {0: 1, 1: 2, 2: 1, 3: 1}, lookup_counts
        send(id=request, result=None)
    elif method == "exit":
        (root / "stopped").touch()
        break
    else:
        raise AssertionError(message)
