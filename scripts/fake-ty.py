"""Scripted ty-shaped stdio peer; used without requiring an installed server."""
import json
from pathlib import Path
import re
import sys


def send(**message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    sys.stdout.buffer.flush()


assert sys.argv[1:] == ["server"], sys.argv
root = Path.cwd()
assert (root / "pyproject.toml").is_file()
source = (root / "pkg/main.py").as_uri()
target = (root / "pkg/helper.pyi").as_uri()
latest = None
while header := sys.stdin.buffer.readline():
    assert header.startswith(b"Content-Length: ") and sys.stdin.buffer.readline() == b"\r\n"
    message = json.loads(sys.stdin.buffer.read(int(header.split(b":")[1])))
    method, params, request = message.get("method"), message.get("params"), message.get("id")
    if method == "initialize":
        assert params["rootUri"] == root.as_uri()
        assert "checkOnSave" not in params["initializationOptions"]
        semantic = params["capabilities"]["textDocument"]["semanticTokens"]
        assert semantic["requests"]["full"] and semantic["augmentsSyntaxTokens"]
        send(id=request, result={"capabilities": {
            "definitionProvider": True, "hoverProvider": True, "textDocumentSync": 1,
            "semanticTokensProvider": {"full": True, "legend": {
                "tokenTypes": ["namespace", "class", "parameter", "selfParameter", "clsParameter",
                               "variable", "property", "function", "method", "keyword", "string",
                               "number", "decorator", "builtinConstant", "typeParameter", "operator",
                               "regexp"],
                "tokenModifiers": ["definition", "readonly", "async", "documentation"],
            }},
        }})
    elif method == "initialized":
        (root / "ty-initialized").touch()
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        doc = params["textDocument"]
        assert doc["uri"] in (source, target)
        if method.endswith("didOpen"):
            assert doc["languageId"] == "python"
        if doc["uri"] == source:
            latest = doc["text"] if method.endswith("didOpen") else params["contentChanges"][0]["text"]
            if latest.startswith("unsaved = "):
                (root / "ty-synced").write_text(latest)
    elif method == "textDocument/semanticTokens/full":
        assert latest is not None
        assert params["textDocument"]["uri"] in (source, target)
        data = []
        if params["textDocument"]["uri"] == source:
            row = column = 0
            kinds = {"self": 3, "cls": 4, "path": 5, "value": 2, "True": 13}
            for next_row, line in enumerate(latest.splitlines()):
                for match in re.finditer(r"\b(self|cls|path|value|True)\b", line):
                    offset = match.start()
                    data.extend([next_row - row, offset if row != next_row else offset - column,
                                 len(match[0]), kinds[match[0]], 0])
                    row, column = next_row, offset
        send(id=request, result={"data": data})
    elif method == "$/cancelRequest":
        pass
    elif method == "textDocument/definition":
        assert params["textDocument"]["uri"] == source and latest.startswith("unsaved = "), latest
        p = {"line": 0, "character": 4}
        send(id=request, result={"uri": target, "range": {"start": p, "end": p}})
    elif method == "textDocument/didClose":
        pass
    elif method == "shutdown":
        send(id=request, result=None)
    elif method == "exit":
        (root / "ty-stopped").touch()
        break
    else:
        raise AssertionError(message)
