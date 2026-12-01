"""A mixed HTML/TypeScript LSP peer; does not require an Angular installation."""
import json
import os
from pathlib import Path
import sys


def send(**message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    sys.stdout.buffer.flush()


probe = f".,{os.environ['DEN_ANGULAR_PROBE']}"
assert sys.argv[1:] == ["--stdio", "--tsProbeLocations", probe, "--ngProbeLocations", probe]
root = Path.cwd()
assert (root / "angular.json").is_file()
html = (root / "src/app.html").as_uri()
component = (root / "src/app.ts").as_uri()
latest = {}
while header := sys.stdin.buffer.readline():
    assert header.startswith(b"Content-Length: ") and sys.stdin.buffer.readline() == b"\r\n"
    message = json.loads(sys.stdin.buffer.read(int(header.split(b":")[1])))
    method, params, request = message.get("method"), message.get("params"), message.get("id")
    if method == "initialize":
        assert params["rootUri"] == root.as_uri()
        send(id=request, result={"capabilities": {"definitionProvider": True, "textDocumentSync": 1}})
    elif method == "initialized":
        with (root / "ng-started").open("a") as log:
            log.write("started\n")
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        doc = params["textDocument"]
        uri = doc["uri"]
        assert uri in (html, component)
        if method == "textDocument/didOpen":
            assert doc["languageId"] == ("html" if uri == html else "typescript")
            latest[uri] = doc["text"]
            if uri == html:
                (root / "opened-template").touch()
        else:
            latest[uri] = params["contentChanges"][0]["text"]
    elif method == "textDocument/definition":
        assert params["textDocument"]["uri"] == html
        assert "UNSAVED_TEMPLATE" in latest[html] and latest[component].startswith("// unsaved")
        p = {"line": 1, "character": 6}
        send(id=request, result={"uri": component, "range": {"start": p, "end": p}})
    elif method == "textDocument/didClose":
        latest.pop(params["textDocument"]["uri"], None)
    elif method == "shutdown":
        send(id=request, result=None)
    elif method == "exit":
        (root / "ng-stopped").touch()
        break
    else:
        raise AssertionError(message)
