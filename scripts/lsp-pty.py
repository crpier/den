#!/usr/bin/env python3
"""Exercise navigation and both jump trails through Den's real terminal and stdio."""
import os
from pathlib import Path
from shlex import quote
import sys
from tempfile import TemporaryDirectory

from pty_session import Session
from lsp_occurrences import run as run_occurrences


def send_wait(keys, marker):
    before = len(session.output)
    session.send(keys)
    session.wait_for(marker, since=before)


with TemporaryDirectory(prefix="den-lsp-") as directory:
    root = Path(directory).resolve()
    src = root / "member/src"
    src.mkdir(parents=True)
    (root / "Cargo.toml").write_text('[workspace]\nresolver = "2"\nmembers = ["member"]\n')
    (root / "member/Cargo.toml").write_text('[package]\nname = "den-lsp-fixture"\nversion = "0.1.0"\nedition = "2021"\n')
    main = src / "main.rs"
    main.write_bytes("/*😀*/ abc(); // ORIGIN\r\nmultiple();\r\ndelayed();\r\nnothing();\r\n".encode())
    first = src / "first #π.rs"
    first.write_bytes("/*😀*/ first_original\r\nreturn_marker\r\n".encode())
    second = src / "second.rs"
    second.write_text("// preceding context\nfn second_target() {}\n")
    fixture = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
    analyzer = root / "rust-analyzer"
    analyzer.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(fixture))}\n")
    analyzer.chmod(0o700)
    session = Session(main, binary=sys.argv[1], columns=110, rows=24, cwd=root,
                      extra_env={"PATH": f"{root}{os.pathsep}{os.environ['PATH']}"})

    try:
        session.wait_for(b"NORMAL")
        session.wait_until(lambda: (root / "initialized").exists(), "server initializes before any input")
        session.wait_until(lambda: (root / "held-outline").exists(), "server is holding background breadcrumbs")
        send_wait(b"2jK", b"Symbol help")
        assert (root / "canceled-outline").exists(), "explicit hover must preempt the held outline"
        send_wait(b"\x1b[27u", "󰆧".encode())
        assert b"stale-outline" not in session.output
        session.send(b"gg")
        send_wait(f":e {first}\r".encode(), b"first_original")
        session.send(b"6lciwfirst_unsaved\x1b[27u")
        send_wait(f":e {main}\r".encode(), b"ORIGIN")
        # The choice of :project must not affect Cargo workspace lookup.
        session.send(f":project {src}\r".encode())
        send_wait(b"6lgd", b"first_unsaved")
        # This edit proves the landing column and exercises incremental sync at the next gd.
        send_wait(b"i!\x1b[27u", b"!first_unsaved")
        session.send(b"/return_marker\r")
        send_wait(b"\x14", b"ORIGIN")  # Ctrl-t ignores the intervening search jump.
        send_wait(b"j0gd", b"Definitions")
        send_wait(b"\x14", b"Regex")  # Ctrl-t advances from default Fuzzy.
        send_wait(b"\x14", b"Exact")
        send_wait(b"\x14", b"Fuzzy")
        session.send(b"\x03")  # Dismiss without recording a definition origin.
        send_wait(b"\x14", b"earlier")
        send_wait(b"gd", b"Definitions")
        send_wait(b"\x0a", b"preceding context")  # Ctrl-j previews the second result.
        send_wait(b"\r", b"second_target")
        send_wait(b"\x0f", b"multiple")  # Accepted definitions also use the ordinary jump trail.
        session.send(b"j0gd")
        session.wait_until(lambda: (root / "pending").exists(), "server is holding the reply")
        before = len(session.output)
        session.send(b"j0gd")
        (root / "release").touch()
        # The toast replaces "Looking up definition…"; unchanged cells need not be emitted.
        session.wait_for(b" No ", since=before)  # No definition found on line four.
        before = len(session.output)
        send_wait(b"gg6lgrr", b"References")  # Show a picker for even one result.
        session.wait_for(b"!first_unsaved", since=before)  # Unsaved preview.
        session.send(b"\x1b[27u")
        send_wait(b"grr", b"References")  # Escape preserved the symbol and its column.
        send_wait(b"\r", b"first_unsaved")
        send_wait(b"\x0f", b"ORIGIN")  # The new lookups use the ordinary jump trail.
        send_wait(b"gri", b"Implementations")
        session.send(b"\r\x03ddQ", drain=False)  # Cancel the open, not its picker.
        session.drain(0.2)
        assert session.child.poll() is None, session.output[-3000:]
        send_wait(b"\r", b"second_target")
        send_wait(b"\x0f", b"ORIGIN")
        send_wait(b"grs", b"fixture::delayed")  # Descend into the symbol tree.
        send_wait(b"\x1b[200~delayed\x1b[201~", b"fixture::")
        # The second opened buffer adds one row above the source.
        send_wait(b"\r", b"\x1b[4;3H")  # Accept the filtered symbol and prove the exact landing.
        before = len(session.output)
        send_wait(b"K", b"Symbol help")
        session.wait_for(b"fn delayed()", since=before)
        session.wait_for(b"Wait for a result.", since=before)
        send_wait(b"\x1b[27uj", b"\x1b[5;3H")  # Close then move, with no focus or jump to the popup.
        session.send(b":qa!\r")
        session.finish()
        assert (root / "stopped").exists(), session.output[-3000:]
        assert b"first_original" in first.read_bytes()  # Sync never saves a dirty document.
    finally:
        session.close()

with TemporaryDirectory(prefix="den-python-lsp-") as directory:
    root = Path(directory).resolve()
    (root / "pyproject.toml").write_text("[tool.ruff]\nline-length = 90\n")
    pkg = root / "pkg"
    pkg.mkdir()
    main = pkg / "main.py"
    original = b"value = helper()\r\n# EOF marker"
    main.write_bytes(original)
    target = pkg / "helper.pyi"
    target.write_text("def helper() -> str: ...\n# DEFINITION-TARGET\n")
    tools = root / "bin"
    tools.mkdir()
    empty_path = root / "no-tools"
    empty_path.mkdir()
    session = Session(main, binary=sys.argv[1], columns=110, rows=24, extra_env={"PATH": str(empty_path)})
    try:
        session.wait_for(b"ty not found on PATH")
        session.send(b"gq")
        # The preceding ty message shares a cell in “Formatting”.
        session.wait_for(b"failed: ruff not found")
        session.send(b":qa!\r")
        session.finish()
        assert main.read_bytes() == original
    finally:
        session.close()

    fixture = Path(__file__).with_name("fake-ty.py").resolve()
    ty = tools / "ty"
    ty.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(fixture))} \"$@\"\n")
    ty.chmod(0o700)
    ruff_script = root / "ruff.py"
    ruff_script.write_text(
        "from pathlib import Path\nimport sys\n"
        f"assert sys.argv[-4:] == ['--no-cache', '--stdin-filename', {str(main)!r}, '-']\n"
        f"assert Path.cwd() == Path({str(pkg)!r})\n"
        "source = sys.stdin.buffer.read()\n"
        "stage = sys.argv[1:-4]\n"
        "fix = ['check', '--fix', '--no-unsafe-fixes', '--exit-zero']\n"
        "if stage == fix:\n"
        "    assert source == b'unsaved = helper()\\r\\n# EOF marker', source\n"
        "    sys.stdout.buffer.write(b'unsaved = helper()\\n# Fixed text')\n"
        "elif stage == fix + ['--select=I001']:\n"
        "    assert source == b'unsaved = helper()\\n# Fixed text', source\n"
        "    sys.stdout.buffer.write(b'unsaved = helper()\\n# Sorted imports')\n"
        "else:\n"
        "    assert stage == ['format']\n"
        "    assert source == b'unsaved = helper()\\n# Sorted imports', source\n"
        f"    if Path({str(root / 'fail-format')!r}).exists():\n"
        "        sys.exit('STAGE-FAILED')\n"
        "    sys.stdout.buffer.write(b'unsaved = helper()\\n# Formatted text\\n')\n"
    )
    ruff = tools / "ruff"
    ruff.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(ruff_script))} \"$@\"\n")
    ruff.chmod(0o700)
    session = Session(main, binary=sys.argv[1], columns=110, rows=24, extra_env={"PATH": str(tools)})
    try:
        session.wait_until(lambda: (root / "ty-initialized").exists(), "ty starts in the nearest Python project before input")
        session.send(b"ciwunsaved\x1b[27u")
        session.wait_until(lambda: (root / "ty-synced").exists(), "ty receives unsaved changes")
        send_wait(b"gd", b"DEFINITION-TARGET")
        send_wait(b"\x14", b"unsaved = helper()")
        # Fail after two successful stages; neither intermediate result may reach the buffer.
        (root / "fail-format").touch()
        send_wait(b"gq", b"STAGE-FAILED")
        assert b"Fixed text" not in session.output and b"Sorted imports" not in session.output
        (root / "fail-format").unlink()
        # The second request must still see the original live snapshot.
        send_wait(b"gq", b"Formatted text")
        assert main.read_bytes() == original
        send_wait(b"u", b"EOF marker")
        send_wait(b"gq", b"Formatted text")
        session.send(b":wq\r")
        session.finish()
        assert main.read_bytes() == b"unsaved = helper()\r\n# Formatted text"
        assert (root / "ty-stopped").exists()
    finally:
        session.close()

with TemporaryDirectory(prefix="den-js-ts-lsp-") as directory:
    root = Path(directory).resolve()
    (root / "package-lock.json").write_text("{}")
    src = root / "src"
    src.mkdir()
    app = src / "app.tsx"
    original = b"const view=<section/>;\r\n// UNSTYLED_MARKER"
    app.write_bytes(original)
    (src / "view.jsx").write_text("const node = <section />;\n")
    (src / "util.js").write_text("export const util = 1;\n")
    (src / "model.ts").write_text("export const MODEL_DEFINITION = 42;\n")
    deno = root / "deno"
    deno.mkdir()
    (deno / "deno.jsonc").write_text("{}")
    (deno / "main.ts").write_text("// DENO_ONLY\n")
    tools = root / "bin"
    tools.mkdir()
    fixture = Path(__file__).with_name("fake-typescript-language-server.py").resolve()
    server = tools / "typescript-language-server"
    server.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(fixture))} \"$@\"\n")
    server.chmod(0o700)
    prettier_script = tools / "prettier.py"
    prettier_script.write_text(
        "from pathlib import Path\nimport sys\n"
        f"assert sys.argv[1:] == ['--stdin-filepath', {str(app)!r}]\n"
        f"assert Path.cwd() == Path({str(src)!r})\n"
        "data = sys.stdin.buffer.read()\n"
        "assert data.startswith(b'// unsaved ') and b'\\r\\n' in data\n"
        "sys.stdout.buffer.write(data.replace(b'\\r\\n', b'\\n').replace(b'UNSTYLED_MARKER', b'CLEAN_MARKER') + b'\\n')\n"
    )
    prettier = tools / "prettier"
    prettier.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(prettier_script))} \"$@\"\n")
    prettier.chmod(0o700)
    session = Session(app, binary=sys.argv[1], columns=110, rows=24, extra_env={"PATH": str(tools)})
    try:
        def opened(language):
            session.wait_until((root / f"opened-{language}").exists, language)

        def edit(path, marker=None):
            command = f":e {path}\r".encode()
            if marker is None:
                session.send(command)
            else:
                send_wait(command, marker)  # Wait for navigation to clear the input fence.

        opened("typescriptreact")
        edit(src / "view.jsx")
        opened("javascriptreact")
        edit(src / "util.js")
        opened("javascript")
        edit(deno / "main.ts")
        session.wait_for(b"DENO_ONLY")
        send_wait(b"gd", b"disabled in Deno projects")
        session.send(b"iDIRTY \x1b[27u")
        edit(app, b"UNSTYLED")
        session.send(b"i// unsaved \x1b[27u")
        send_wait(b"gd", b"MODEL_DEFINITION")
        opened("typescript")
        edit(app, b"UNSTYLED")
        send_wait(b"gq", b"CLEAN")  # The shared suffix may not repaint.
        assert app.read_bytes() == original
        send_wait(b"u", b"UNSTYLED")
        prettier.unlink()
        send_wait(b"gq", b"Formatting failed: prettier")
        session.send(b":w\r")
        session.wait_until(lambda: app.read_bytes() == b"// unsaved " + original, "one undo retained preceding edit and CRLF/EOF")
        session.send(b":qa!\r")
        session.finish()
        assert (root / "ts-started").read_text() == "started\n"
        assert (root / "ts-stopped").exists()
        assert (deno / "main.ts").read_text() == "// DENO_ONLY\n"
    finally:
        session.close()

with TemporaryDirectory(prefix="den-angular-lsp-") as directory:
    root = Path(directory).resolve()
    ordinary = root / "index.html"
    ordinary.write_text("<h1>PLAIN_HTML</h1>\n")
    project = root / "workspace"
    src = project / "src"
    src.mkdir(parents=True)
    (project / "angular.json").write_text("{}")
    template = src / "app.html"
    template.write_text("<p>{{ displayName }}</p>\n")
    component = src / "app.ts"
    component.write_text("// Component source\nconst BEHIND_TEMPLATE = true;\n")
    tools = root / "bin"
    tools.mkdir()
    fixture = Path(__file__).with_name("fake-ngserver.py").resolve()
    server = tools / "ngserver"
    server.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(fixture))} \"$@\"\n")
    server.chmod(0o700)
    session = Session(ordinary, binary=sys.argv[1], columns=125, rows=24,
                      extra_env={"PATH": str(tools), "DEN_ANGULAR_PROBE": str(root / 'probe')})
    try:
        session.wait_for(b"PLAIN_HTML")
        send_wait(b"gd", b"Angular workspace (angular.json)")
        assert not (project / "ng-started").exists()
        session.send(f":e {template}\r".encode())
        session.wait_until((project / "opened-template").exists, "Angular template startup")
        session.send(f":e {component}\r".encode())
        session.wait_for(b"BEHIND_TEMPLATE")
        session.send(b"i// unsaved \x1b[27u")
        send_wait(f":e {template}\r".encode(), b"displayName")
        session.send(b"iUNSAVED_TEMPLATE \x1b[27u")
        send_wait(b"gd", b"BEHIND_TEMPLATE")
        session.send(b":qa!\r")
        session.finish()
        assert (project / "ng-started").read_text() == "started\n"
        assert (project / "ng-stopped").exists()
        assert template.read_text() == "<p>{{ displayName }}</p>\n"
        assert component.read_text() == "// Component source\nconst BEHIND_TEMPLATE = true;\n"
    finally:
        session.close()

with TemporaryDirectory(prefix="den-ruff-lint-") as directory:
    root = Path(directory).resolve()
    source = root / "check.py"
    source.write_bytes(b"original\n")
    seen = root / "lint-input"
    fixture = root / "ruff.py"
    fixture.write_text(
        "from pathlib import Path\nimport json, sys\n"
        f"assert sys.argv[1:] == ['check', '--no-fix', '--no-fix-only', '--no-cache', "
        f"'--force-exclude', '--output-format=json', '--stdin-filename', {str(source)!r}, '-']\n"
        "data = sys.stdin.buffer.read()\n"
        f"Path({str(seen)!r}).write_bytes(data)\n"
        "marker = 'UNSAVED-LINT' if data == b'updated_original\\n' else 'OPEN-LINT'\n"
        "print(json.dumps([{'code': 'F821', 'message': marker, "
        "'location': {'row': 1, 'column': 1}, 'end_location': {'row': 1, 'column': 2}}]))\n"
        "sys.exit(1)\n"
    )
    ruff = root / "ruff"
    ruff.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(fixture))} \"$@\"\n")
    ruff.chmod(0o700)
    session = Session(source, binary=sys.argv[1], columns=110, rows=24, extra_env={"PATH": str(root)})
    try:
        session.wait_for(b"OPEN-LINT")
        assert seen.read_bytes() == b"original\n"
        session.send(b"iupdated_")
        session.drain(0.35)  # Longer than the lint debounce, still in Insert.
        assert seen.read_bytes() == b"original\n"
        send_wait(b"\x1b[27u", b"UNSAVED-LINT")
        assert seen.read_bytes() == b"updated_original\n"
        send_wait(b"g;", b"Diagnostics")
        assert source.read_bytes() == b"original\n"
        session.send(b"\x1b[27u:q!\r")
        session.finish()
    finally:
        session.close()

with TemporaryDirectory(prefix="den-lsp-projects-") as directory:
    root = Path(directory).resolve()
    projects = [root / f"project{i}" for i in range(5)]
    sources = [project / "src/main.rs" for project in projects]
    for i, source in enumerate(sources):
        source.parent.mkdir(parents=True)
        (projects[i] / "Cargo.toml").write_text(f'[package]\nname = "fixture{i}"\nversion = "0.1.0"\n')
        source.write_text(f"fn main() {{}} // SOURCE-{i}\n")
    fixture = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
    analyzer = root / "rust-analyzer"
    analyzer.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(fixture))} --project-pool\n")
    analyzer.chmod(0o700)
    session = Session(sources[0], binary=sys.argv[1], columns=110, rows=24,
                      extra_env={"PATH": f"{root}{os.pathsep}{os.environ['PATH']}"})

    def visit(i):
        send_wait(f":e {sources[i]}\r".encode(), f"SOURCE-{i}".encode())
        session.wait_until(lambda: (projects[i] / "starts").exists(), "server starts on focus before lookup")
        send_wait(b"K", f"Hover from project{i}:".encode())
        session.send(b"\x1b[27u")

    try:
        session.wait_until(lambda: (projects[0] / "starts").exists(), "first server starts")
        session.send(b"A UNSAVED\x1b[27u")
        visit(1)
        send_wait(f":e {sources[0]}\r".encode(), b"UNSAVED")
        send_wait(b"K", b"Hover from project0: fn main() {} // SOURCE-0 UNSAVED")
        session.send(b"\x1b[27u")
        assert (projects[0] / "starts").read_text() == "started\n"
        assert not any((project / "stopped").exists() for project in projects[:2])
        for i in (2, 3, 4):
            visit(i)
        assert (projects[1] / "stopped").exists(), "least recently used server was not evicted"
        assert not (projects[0] / "stopped").exists()
        session.send(b":qa!\r")
        session.finish()
        assert all((project / "stopped").exists() for project in projects)
        assert b"UNSAVED" not in sources[0].read_bytes()
    finally:
        session.close()

run_occurrences(sys.argv[1], scripted=True)
print("LSP PTY: Rust occurrence jumps and cancellation; Rust, Python, JS/TS and Angular startup, roots and eligibility, warm reuse and eviction, unsaved sync, navigation, stale replies, shutdown, optional-tool warnings, Ruff cleanup/lint and explicit Prettier OK")
