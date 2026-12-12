#!/usr/bin/env python3
# /// script
# requires-python = ">=3.10"
# dependencies = ["pyte==0.8.2"]
# ///
"""Check intermediate screen colors through the real Den executable."""
import argparse
import fcntl
import json
import os
import re
import shlex
import signal
import struct
import subprocess
import sys
import termios
from pathlib import Path
import tempfile
import time

import pyte

from pty_session import Session

ROWS = 20
COLUMNS = 60
SENTINEL = "// unchanged"
COMMENT = "445566"
SEARCH = "778899"
BRACKETS = "665544"
SOURCE = f"{SENTINEL}\nfn main() {{}}\n"
SEMANTIC_SOURCE = "fn probe(thing: i32) {}\nfn main() {}\n"
INDENT_SOURCE = "root\n  outer\n    nested\n    same block\n  tail\nroot\n"
SEMANTIC_THEME = {"syntax": {"keyword": "#112244", "parameter": "#885566", "property": "#66AA55"}}
THEME = {"foreground": "#112233", "search_match": f"#{SEARCH}", "bracket_match": f"#{BRACKETS}",
         "syntax": {"comment": f"#{COMMENT}"}}


class DenScreen(pyte.Screen):
    def __init__(self, observe, columns=COLUMNS):
        super().__init__(columns, ROWS)
        self.observe = observe

    def set_mode(self, *modes, **kwargs):
        super().set_mode(*modes, **kwargs)
        if kwargs.get("private") and 25 in modes:
            # Ratatui has emitted the cell differences by the time it shows
            # the cursor. This is a cell checkpoint, not a cursor-position
            # checkpoint: the final cursor move can follow this sequence.
            self.observe(self)

    def cells(self, x, y, length):
        return [self.buffer[y][column] for column in range(x, x + length)]


def active_indent_guide(binary, root, trace, output):
    root.mkdir()
    source = root / "indent.txt"
    source.write_text(INDENT_SOURCE)
    outer = [(2, y) for y in range(1, 5)]
    nested = [(4, 2), (4, 3)]
    frames = []

    def observe(screen):
        guides = [(x, y, cell.fg) for y, row in sorted(screen.buffer.items())
                  for x, cell in sorted(row.items()) if cell.data == "▎"]
        bright = [(x, y) for x, y, fg in guides if fg == "cad3f5"]
        status = screen.display[-1].strip()
        frames.append((status.rsplit(" ", 1)[-1], bright))
        trace.append({"phase": "active indent", "guides": guides, "status": status})

    screen = DenScreen(observe)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    session = Session(source, binary=binary, rows=ROWS, columns=COLUMNS, on_output=receive)
    try:
        session.wait_until(lambda: "outer" in screen.display[1], "indent fixture")
        session.send(b"j", drain=False)
        session.wait_until(lambda: ("2:1", outer) in frames, "initial outer guide")
        session.send(b"j", drain=False)
        session.wait_until(lambda: ("3:1", nested) in frames, "nested guide to settle without another key")
        assert next(bright for pos, bright in frames if pos == "3:1") == outer
        assert screen.cursor.y == 2, "settling the guide moved the caret"
        session.send(b"G", drain=False)
        session.wait_until(lambda: ("7:1", []) in frames, "active guide to clear on an unindented row")
        assert next(bright for pos, bright in frames if pos == "7:1") == nested
        session.send(b":q\r")
        session.finish()
    finally:
        session.close()


def highlighting(binary, root, trace, output):
    source = root / "sample.rs"
    source.write_text(SOURCE)
    theme_path = root / "config" / "den" / "theme.json"
    theme_path.parent.mkdir(parents=True)
    theme_path.write_text(json.dumps(THEME))
    phase = "startup"
    problems = {}
    observed = set()
    started = time.monotonic()

    def observe(screen):
        observed.add(phase)
        cells = screen.cells(2, 0, len(SENTINEL))
        text = "".join(cell.data for cell in cells)
        foregrounds = sorted({cell.fg for cell in cells})
        trace.append({"phase": phase, "ms": round((time.monotonic() - started) * 1000, 2),
                      "sentinel": text, "foregrounds": foregrounds})
        if phase not in ("startup", "exit") and (text != SENTINEL or foregrounds != [COMMENT]):
            problems.setdefault(phase, trace[-1])

    screen = DenScreen(observe)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    def is_colored(text, y):
        cells = screen.cells(2, y, len(text))
        return ("".join(cell.data for cell in cells) == text
                and all(cell.fg == COMMENT for cell in cells))

    session = Session(source, binary=binary, rows=ROWS, columns=COLUMNS, on_output=receive,
                      cwd=root)
    try:
        session.wait_until(lambda: is_colored(SENTINEL, 0), "initial comment color")

        def send(label, keys):
            nonlocal phase
            phase = label
            trace.append({"phase": phase, "input_hex": keys.hex(),
                          "ms": round((time.monotonic() - started) * 1000, 2)})
            session.send(keys, drain=False)

        def wait_edit(text):
            session.wait_until(lambda: screen.display[1][2:].rstrip() == text
                               and is_colored(SENTINEL, 0), f"edit {text!r} and recovered color")

        send("single edit", b"jAx")
        wait_edit("fn main() {}x")
        # Alternating inserts and deletes stress revisions without scrolling
        # the sentinel out of view. The final y proves the burst was consumed.
        send("rapid edit burst", b"x\x7f" * 120 + b"y")
        wait_edit("fn main() {}xy")
        send("syntax change", b"\x1b[27u0i// ")
        session.wait_until(lambda: is_colored("// fn main() {}xy", 1), "new comment color")
        pair_x = 2 + len("// fn main")
        send("matching brackets", b"\x1b[27u0f(")
        session.wait_until(lambda: all(cell.bg == BRACKETS for cell in screen.cells(pair_x, 1, 2)),
                           "both brackets highlighted")
        send("leave matching brackets", b"2l")
        session.wait_until(lambda: all(cell.bg != BRACKETS for cell in screen.cells(pair_x, 1, 2)),
                           "bracket highlight clears on cursor motion")

        def match_is_highlighted():
            cells = screen.cells(2 + len("// fn "), 1, len("main"))
            return all(cell.bg == SEARCH for cell in cells)

        def search_count_at_edge():
            return screen.display[-1].endswith("1/1  2:7")

        match_x = 2 + len("// fn ")
        upper_rows = screen.display[2:4]
        send("partial search preview", b"0/mai")
        session.wait_until(lambda: screen.cells(match_x, 1, 1)[0].reverse
                           and all(cell.bg == SEARCH for cell in screen.cells(match_x, 1, 3))
                           and screen.cells(match_x + 3, 1, 1)[0].bg != SEARCH
                           and "/mai" in screen.display[4]
                           and "Search  Exact · smart · ignore case" in screen.display[3]
                           and screen.display[-1].startswith(" SEARCH · INSERT  ")
                           and search_count_at_edge(),
                           "partial match highlight and preview caret before Enter")
        send("leave search Insert but keep preview", b"\x1b[27u")
        session.wait_until(lambda: screen.display[-1].startswith(" SEARCH · NORMAL  ")
                           and search_count_at_edge(), "search prompt Normal mode")
        send("cancel search preview", b"\x1b[27u")
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) == (2, 1)
                           and all(cell.bg != SEARCH for cell in screen.cells(match_x, 1, 4)),
                           "Escape restores the document cursor and clears preview")

        send("search highlight", b"\x1b[27u/main\r")
        session.wait_until(lambda: match_is_highlighted()
                           and screen.display[-1].startswith(" NORMAL")
                           and search_count_at_edge(),
                           "complete search highlight and count in the bottom status row")
        assert screen.display[2:4] == upper_rows, "search must not show a toast"
        send("escape clears search", b"\x1b[27u")
        session.wait_until(lambda: is_colored("// fn main() {}xy", 1), "syntax restored after Escape")
        assert not match_is_highlighted()
        assert not search_count_at_edge()
        send("repeat restores search", b"n")
        session.wait_until(lambda: match_is_highlighted() and search_count_at_edge(),
                           "search highlight and status count restored by n")
        send("shift the match during Insert", b"0i!")
        session.wait_until(lambda: screen.display[1][2:].startswith("!// fn main")
                           and all(cell.bg == SEARCH for cell in screen.cells(match_x + 1, 1, 4))
                           and (screen.cursor.x, screen.cursor.y) == (3, 1),
                           "edit-driven refresh moves the highlights but not the caret")
        send("restore original match coordinates", b"\x7f\x1b[27u")
        session.wait_until(match_is_highlighted, "search highlights refresh after backspace")

        position = screen.display[-1].split()[-1]
        for seq, pending in [(b"2", "2"), (b"d", "2d"), (b"3i", "2d3i"),
                             (b"\x1b[27u", " "), (b"[", "["), (b"\x03", " ")]:
            send(f"showcmd: {seq!r}", seq)
            session.wait_until(lambda: screen.display[-1].endswith(f"{pending} {position}"),
                               f"pending keys {pending!r} before unchanged coordinates")

        # The edit changes row 1; compare the other toast rows to their pre-search state.
        send("shortcut toast", b"0llhx")
        session.wait_until(lambda: "Tip: X deletes" in screen.display[2], "shortcut toast at top right")
        session.wait_until(lambda: screen.display[2:4] == upper_rows, "toast expires without input")
        send("repeat shortcut toast", b"0llhx")
        session.wait_until(lambda: "Tip: X deletes" in screen.display[2], "toast returns after another hx")
        send("submit the Ex alias for clearing search highlights", b":nohlsearch\r")
        session.wait_until(lambda: "Tip: Esc clears search highlights" in screen.display[2],
                           "Ex shortcut coaching replaces the previous toast")
        send("force close the unsaved fixture", b"ZQ")
        session.finish()
        missing = {"single edit", "rapid edit burst", "syntax change"} - observed
        assert not missing, f"No screen checkpoints during {missing}"
        assert not problems, f"Unchanged cells lost color: {problems}"
    finally:
        session.close()


def python_semantic_overlay(binary, root, output):
    (root / "pkg").mkdir(parents=True)
    (root / "pyproject.toml").touch()
    source = root / "pkg/main.py"
    original = ("class Probe:\n    def method(self, value):\n        return self.path, value, True\n\n"
                "    @classmethod\n    def make(cls):\n        return cls()\n\n"
                "if item.method(limit=1):\n    pass\n")
    source.write_text(original)
    theme_path = root / "config/den/theme.json"
    theme_path.parent.mkdir(parents=True)
    theme_path.write_text(json.dumps({"foreground": "#112233", "syntax": {
        "parameter": "#885566", "literal": "#66aa55", "function": "#224466",
        "keyword": "#112244", "receiver": "#aa4455", "property": "#778899",
    }}))
    tools = root / "bin"
    tools.mkdir()
    fixture = Path(__file__).with_name("fake-ty.py").resolve()
    ty = tools / "ty"
    ty.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(fixture))} \"$@\"\n")
    ty.chmod(0o700)
    def has_color(row, word, color):
        start = screen.display[row].find(word, 2)
        return start >= 0 and all(cell.fg == color for cell in screen.cells(start, row, len(word)))

    env = {"XDG_CONFIG_HOME": str(root / "config"), "PATH": str(tools)}
    (root / "no-tools").mkdir()
    for available in [False, True]:
        screen = DenScreen(lambda _: None)
        parser = pyte.ByteStream(screen)

        def receive(chunk):
            output.extend(chunk)
            parser.feed(chunk)

        session = Session(source, binary=binary, rows=ROWS, columns=COLUMNS, on_output=receive,
                          extra_env=env if available else {**env, "PATH": str(root / "no-tools")})
        try:
            session.wait_until(lambda: has_color(8, "method", "224466")
                               and has_color(8, "limit", "885566")
                               and has_color(8, "if", "112244")
                               and has_color(1, "self", "aa4455")
                               and has_color(5, "cls", "aa4455")
                               and has_color(6, "cls", "224466"), "Python call, receiver and keyword colors")
            keyword = screen.display[8].index("if", 2)
            assert all(cell.italics for cell in screen.cells(keyword, 8, 2))
            if not available:
                assert has_color(2, "path", "778899") and has_color(2, "value", "112233")
            else:
                session.wait_until(lambda: has_color(2, "path", "112233")
                                   and has_color(2, "value", "885566")
                                   and has_color(2, "True", "66aa55"), "ty differentiates variables and parameters")
                session.send(b"3GA, value\x1b[27u")
                session.wait_until(lambda: screen.display[2].rstrip().endswith("True, value")
                                   and all(cell.fg == "885566" for cell in screen.cells(
                                       screen.display[2].rfind("value"), 2, 5)), "ty colors a new unsaved parameter use")
            session.send(b":qa!\r")
            session.finish()
            assert source.read_text() == original
        finally:
            session.close()


def semantic_overlay(binary, root, trace, output):
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname = "den-semantic-pty"\nversion = "0.1.0"\nedition = "2021"\n')
    source = root / "src/main.rs"
    source.write_text(SEMANTIC_SOURCE)
    config_home = root / "config"
    (config_home / "den").mkdir(parents=True)
    (config_home / "den/theme.json").write_text(json.dumps(SEMANTIC_THEME))
    fixture = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
    analyzer = root / "rust-analyzer"
    analyzer.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(fixture))} --semantic\n")
    analyzer.chmod(0o700)
    problems = []
    phase = "semantic startup"

    def observe(screen):
        row = screen.display[0][2:].rstrip()
        column = row.find("thing")
        if column < 0:
            return
        colors = {cell.fg for cell in screen.cells(2 + column, 0, 5)}
        if ((phase == "semantic shifted" and column == 11 and colors != {"885566"})
                or (phase in {"semantic startup", "semantic shifted", "semantic preempted by gd"}
                    and "8bd5ca" in colors)
                or (phase == "semantic newer revision" and "66aa55" in colors)):
            problems.append((phase, row, sorted(colors)))

    # Leave room for feedback on the left and progress on the right during gd.
    columns = 100
    screen = DenScreen(observe, columns)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    session = Session(source, binary=binary, rows=ROWS, columns=columns, on_output=receive,
                      extra_env={"PATH": f"{root}{os.pathsep}{os.environ['PATH']}",
                                 "XDG_CONFIG_HOME": str(config_home)})
    try:
        def send(label, data):
            nonlocal phase
            phase = label
            trace.append({"phase": label, "input_hex": data.hex()})
            session.send(data, drain=False)

        def token_matches(column, color):
            return all(cell.fg == color for cell in screen.cells(column, 0, 5))

        session.wait_until(lambda: screen.buffer[0][2].fg == "112244"
                           and (root / "first-token-request").exists(), "Tree-sitter colors before tokens arrive")
        assert not token_matches(11, "885566")
        session.wait_until(lambda: "10% Indexing" in screen.display[2]
                           and "Fetching metadata" in screen.display[3],
                           "two concurrent progress rows without input")
        assert screen.display[1].index("rust-analyzer") > 20
        assert screen.display[-1].startswith(" NORMAL")
        assert (screen.cursor.x, screen.cursor.y) == (2, 0)
        (root / "release-tokens").touch()
        session.wait_until(lambda: token_matches(11, "885566") and "42% Indexing" in screen.display[2]
                           and "✓ Fetching metadata" in screen.display[3],
                           "updated work and lingered completion beside semantic color")
        session.wait_until(lambda: "Fetching metadata" not in screen.display[3],
                           "completed row expires while indexing is still active")
        assert "42% Indexing" in screen.display[2]
        (root / "finish-indexing").touch()
        session.wait_until(lambda: "✓ Indexing" in screen.display[2], "final row lingers after work ends")
        session.wait_until(lambda: "rust-analyzer" not in screen.display[1],
                           "progress toast disappears without input")
        send("semantic shifted", b"i  \x1b[27u")
        session.wait_until(lambda: (root / "held-token-request").exists() and token_matches(13, "885566"),
                           "old color follows text while newer tokens are withheld")
        send("semantic preempted by gd", b"gd")
        session.wait_until(lambda: (screen.cursor.y, screen.cursor.x) == (1, 5),
                           "gd finishes despite held token response")
        session.wait_until(lambda: token_matches(13, "66aa55"), "current token response replaces provisional color")
        send("move caret away from toast area", b"gg")
        session.wait_until(lambda: screen.cursor.y == 0, "caret above both toast boxes")
        phase = "server requested refresh"
        (root / "refresh-now").touch()
        session.wait_until(lambda: "Building crate graph" in screen.display[2], "progress resumes for later work")
        session.wait_until(lambda: token_matches(13, "8bd5ca"), "slow server refresh repaints the same revision while idle")
        send("semantic stale revision", b"ggi  \x1b[27u")
        session.wait_until(lambda: (root / "held-stale-revision").exists() and token_matches(15, "8bd5ca"),
                           "old semantic colors survive while edited revision is held")
        send("semantic newer revision", b"0i  \x1b[27u")
        session.wait_until(lambda: token_matches(17, "885566"), "new edit cancels the held request and gets fresh colors")
        assert not problems, problems
        send("semantic exit", b":qa!\r")
        session.finish()
        assert (root / "semantic-stopped").exists()
    finally:
        session.close()


def diagnostics_overlay(binary, root, trace, output):
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname = "den-diagnostic-pty"\nversion = "0.1.0"\nedition = "2021"\n')
    source = root / "src/main.rs"
    original = "// 😀 prefix\nfn main() {}\nlet x;\n"
    source.write_text(original)
    fixture = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
    analyzer = root / "rust-analyzer"
    analyzer.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(fixture))} --diagnostics\n")
    analyzer.chmod(0o700)
    screen = pyte.Screen(90, 18)
    parser = pyte.ByteStream(screen)
    pending = b""

    def receive(chunk):
        nonlocal pending
        output.extend(chunk)
        data = pending + chunk
        # Pyte cannot parse the colon-form underline color. Strip only that SGR
        # parameter, leaving underline and adjacent attributes intact. Keep a
        # split escape sequence until the next PTY read; preserve raw artifacts.
        partial = re.search(rb"\x1b(?:\[[0-?]*[ -/]*)?\Z", data)
        pending = partial[0] if partial else b""
        if partial:
            data = data[:partial.start()]
        data = re.sub(rb"\x1b\[58:[0-9:]+(?:;([0-9;]+))?m",
                      lambda match: b"\x1b[" + match[1] + b"m" if match[1] else b"", data)
        parser.feed(data)

    session = Session(source, binary=binary, rows=18, columns=90, on_output=receive,
                      extra_env={"PATH": f"{root}{os.pathsep}{os.environ['PATH']}"})
    try:
        def visible(text):
            return any(text in line for line in screen.display)

        def send(label, data):
            trace.append({"phase": label, "input_hex": data.hex()})
            session.send(data, drain=False)

        session.wait_until(lambda: visible("■■ unexpected emoji") and visible("another issue"),
                           "versioned diagnostics displayed without editing or semantic support")
        assert not visible("bad surrogate position")
        send("jump to diagnostic", b"]d")
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) == (5, 0)
                           and visible("Diagnostics") and visible("second line of detail"),
                           "UTF-16 jump lands on emoji and opens multiline details")
        send("dismiss jump preview and open explicit details", b"\x1b[27ug;")
        session.wait_until(lambda: visible("Diagnostics") and visible("second line of detail")
                           and (screen.cursor.x, screen.cursor.y) == (5, 0), "first g; keeps the source caret")
        send("repeat g; to focus the existing preview", b"g;")
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) != (5, 0)
                           and 'unexpected emoji' in screen.display[screen.cursor.y], "second g; moves the caret inside")
        send("move down inside diagnostic details", b"j" * 13)
        session.wait_until(lambda: "additional context 11" in screen.display[screen.cursor.y], "preview caret reaches final line")
        send("close the focused preview", b"\x1b[27u")
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) == (5, 0) and not visible("Diagnostics"),
                           "Escape restores the source caret")
        send("jump onward", b"]d")
        session.wait_until(lambda: visible("Diagnostics") and (screen.cursor.x, screen.cursor.y) == (6, 2),
                           "next diagnostic skips duplicate position and shows its details")
        send("jump to previous diagnostic", b"[d")
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) == (5, 0)
                           and visible("Diagnostics") and visible("second line of detail"), "previous diagnostic and its details")
        send("type while the previous diagnostic is still on screen", b"A!")
        session.wait_until(lambda: (root / "stale-sent").exists() and visible("prefix!"),
                           "edit synced and stale and unrelated replies sent")
        session.drain(0.12)
        assert visible("unexpected emoji") and visible("another issue")
        assert not visible("STALE ISSUE") and not visible("WRONG DOCUMENT")
        (root / "publish-current").touch()
        session.wait_until(lambda: not visible("unexpected emoji") and not visible("another issue"),
                           "fresh publication hides previous messages during Insert")
        assert not visible("current revision warning")
        send("leave Insert to reveal the deferred publication", b"\x1b[27u")
        session.wait_until(lambda: visible("current revision warning"), "current diagnostic appears on Escape")
        send("enter Insert without changing the revision", b"a")
        session.wait_until(lambda: visible("INSERT"), "Insert before empty publication")
        assert visible("current revision warning")
        (root / "clear-diagnostics").touch()
        session.wait_until(lambda: not visible("current revision warning"), "empty publication clears during Insert")
        send("leave Insert after empty publication", b"\x1b[27u")
        session.wait_until(lambda: visible("NORMAL"), "Normal after clear")
        assert not visible("current revision warning")
        send("diagnostics exit", b":qa!\r")
        session.finish()
        assert (root / "diagnostic-stopped").exists()
        assert source.read_text() == original
    finally:
        session.close()


def completion_menu(binary, root, trace, output):
    source = root / "completion.txt"
    source.write_text("push push_mut publish\n\n")
    screen = pyte.Screen(60, 12)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    session = Session(source, binary=binary, rows=12, columns=60, on_output=receive)
    try:
        def send(label, data, condition):
            trace.append({"phase": label, "input_hex": data.hex()})
            session.send(data, drain=False)
            session.wait_until(condition, label)

        def menu():
            return any("Word" in row for row in screen.display)

        session.wait_until(lambda: "NORMAL" in screen.display[-1], "editor ready for completion replay")
        send("first word character opens local completions", b"jip",
             lambda: menu() and screen.display[1][2:].strip() == "p")
        send("typing refilters automatically", b"u",
             lambda: menu() and screen.display[1][2:].strip() == "pu")
        send("fuzzy query with no matches", b"z", lambda: not menu() and "puz" in screen.display[1])
        send("backspace recovers candidates", b"\x7f", menu)
        send("dismiss without accepting", b"\x1b[101;5u", lambda: not menu() and screen.display[1][2:].strip() == "pu")
        send("keep the menu dismissed while typing the same word", b"s",
             lambda: not menu() and screen.display[1][2:].strip() == "pus")
        send("reopen local completions", b"\x1b[32;5u", menu)
        send("accept selected completion", b"\t", lambda: not menu() and screen.display[1][2:].strip() == "push")
        session.send(b"\x1b[27u:qa!\r")
        session.finish()
    finally:
        session.close()


def rust_completion(binary, root, trace, output):
    (root / "src").mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname = "den-completion-pty"\nversion = "0.1.0"\nedition = "2021"\n')
    source = root / "src/main.rs"
    original = "// Rust completion fixture\nfn main() {\n    let items = vec![1];\n    /*😀*/ items\n}\n"
    source.write_text(original)
    (source.parent / "other.rs").touch()
    (source.parent / "other-dir").mkdir()
    (root / "outside.rs").touch()
    fixture = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
    analyzer = root / "rust-analyzer"
    analyzer.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(fixture))} --completion\n")
    analyzer.chmod(0o700)
    screen = pyte.Screen(100, 18)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    session = Session(source, binary=binary, rows=18, columns=100, on_output=receive,
                      extra_env={"PATH": f"{root}{os.pathsep}{os.environ['PATH']}"})
    try:
        def send(label, data, condition):
            trace.append({"phase": label, "input_hex": data.hex()})
            session.send(data, drain=False)
            session.wait_until(condition, label)

        session.wait_until(lambda: "NORMAL" in screen.display[-1], "editor ready for Rust completion")
        send("dot requests Rust completion", b"4GA.", lambda: (root / "hold-completion").exists())
        send("typing supersedes a held request", b"pu", lambda: any("fn(&mut self, T)" in row and "Method" in row for row in screen.display))
        assert all(not any(bad in row for bad in ("STALE_METHOD", "push_snippet", "push_import", "push_invalid"))
                   for row in screen.display)
        assert any("pump" in row for row in screen.display)
        send("warm list refilters while the newer server reply is held", b"s",
             lambda: (root / "hold-refilter").exists() and "items.pus" in screen.display[3]
             and any("push" in row and "Method" in row for row in screen.display)
             and not any("pump" in row for row in screen.display))
        send("Tab applies the rebased UTF-16 completion before the reply", b"\t",
             lambda: "items.push" in screen.display[3])
        send("hold completion again", b".", lambda: (root / "hold-gd").exists())
        send("gd preempts completion", b"\x1b[27ugd", lambda: screen.cursor.y == 1)
        assert (root / "completion-canceled").read_text().count("canceled") == 3
        assert output.find(b"STALE_METHOD") == -1
        send("open a callable completion", b"u4GA.ca", lambda: any("call(…)" in row and "Method" in row for row in screen.display))
        session.drain(.6)
        assert not any("Run the call" in row for row in screen.display)
        send("read documentation only on demand", b"\x1b[32;5u", lambda: any("Run the call" in row for row in screen.display))
        send("scroll documentation", b"\x1b[100;5u", lambda: any("Details 8" in row for row in screen.display))
        assert "items.ca" in screen.display[3]
        send("accept the call and show its signature", b"\t", lambda: "items.call(first, count)" in screen.display[3]
             and any("Signature" in row and any("fn(&self, i32, usize)" in line for line in screen.display) for row in screen.display))
        send("type an argument with an automatic completion", b"i", lambda: "items.call(i, count)" in screen.display[3]
             and any("Tab: next arg" in row for row in screen.display)
             and any("items" in row and "Word" in row for row in screen.display))
        send("Tab advances without accepting an unselected word", b"\t", lambda: "items.call(i, count)" in screen.display[3]
             and any("Tab: exit call" in row for row in screen.display))
        send("replace the second argument and Tab out of the call", b"2\t;", lambda: "items.call(i, 2);" in screen.display[3]
             and not any("Signature" in row for row in screen.display))
        send("undo the whole insert as one group", b"\x1b[27uu", lambda: "items.call" not in screen.display[3])
        send("dot repeats the accepted call and argument edits", b".", lambda: "items.call(i, 2);" in screen.display[3])
        import_hint = "use std::collections::HashMap"
        has_hint = lambda: any(import_hint in row and "Struct" in row for row in screen.display)
        has_import = lambda: any(import_hint + ";" in row for row in screen.display)
        send("show the import without touching the document", b"u4GA HashM", has_hint)
        assert not has_import() and "items HashM" in screen.display[3]
        send("request the chosen import", b"\t", lambda: (root / "resolve-held").exists()
             and any("Import pending" in row for row in screen.display))
        send("inspect the pending import without canceling", b"\x1b[32;5u", lambda: sum(import_hint in row for row in screen.display) >= 2)
        assert not (root / "resolve-canceled").exists()
        send("cancel the import by typing", b"x", lambda: (root / "resolve-canceled").exists() and "HashMx" in screen.display[3]
             and any("Import canceled" in row for row in screen.display))
        assert not has_import()
        send("request the current import suggestion again", b"\x7f", has_hint)
        send("apply the name and import together", b"\t", lambda: has_import() and "items HashMap" in screen.display[5])
        send("one undo removes both the name and import", b"\x1b[27uu", lambda: not has_import()
             and "/*😀*/ items" in screen.display[3] and not any("HashM" in row for row in screen.display))
        send("offer quoted paths from the file's own directory", b'4GA; include_str!("./o',
             lambda: any("other.rs" in row and "File" in row for row in screen.display)
             and any("other-dir/" in row and "Folder" in row for row in screen.display))
        assert not any("outside.rs" in row for row in screen.display)
        assert 'include_str!("./o ' in screen.display[3]
        send("accept the file, then type the closing quote and parenthesis", b'\x1b[B\t")',
             lambda: 'include_str!("./other.rs")' in screen.display[3])
        send("undo the path completion", b"\x1b[27uu", lambda: not any("include_str!" in row for row in screen.display))
        assert source.read_text() == original
        session.send(b":qa!\r")
        session.finish()
        assert (root / "completion-stopped").exists()
    finally:
        session.close()


def startup_completion(binary, root, trace, output):
    for case, change, expected in [
        ("unchanged", b"", ["early:", "ready:"]),
        ("edited", b"p", ["early:", "early:p", "ready:p"]),
        ("moved", b"\x1b[D", ["early:"]),
        ("dismissed", b"\x1b[101;5u", ["early:"]),
        ("still empty", b"", ["early:", "ready:"]),
    ]:
        workspace = root / case
        (workspace / "src").mkdir(parents=True)
        (workspace / "Cargo.toml").write_text('[package]\nname = "den-startup-completion-pty"\nversion = "0.1.0"\nedition = "2021"\n')
        source = workspace / "src/main.rs"
        source.write_text("fn main() {\n    let items = vec![1];\n    items\n}\n")
        fixture = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
        analyzer = workspace / "rust-analyzer"
        analyzer.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(fixture))} --startup-completion\n")
        analyzer.chmod(0o700)
        if case == "still empty":
            (workspace / "empty-after-ready").touch()
        screen = pyte.Screen(80, 16)
        parser = pyte.ByteStream(screen)

        def receive(chunk):
            output.extend(chunk)
            parser.feed(chunk)

        def requests():
            log = workspace / "startup-requests"
            return log.read_text().splitlines() if log.exists() else []

        def menu():
            return any("ready at startup" in row and "Method" in row for row in screen.display)

        session = Session(source, binary=binary, rows=16, columns=80, on_output=receive,
                          extra_env={"PATH": f"{workspace}{os.pathsep}{os.environ['PATH']}"})
        try:
            def send(label, data):
                trace.append({"phase": f"startup {case}: {label}", "input_hex": data.hex()})
                session.send(data, drain=False)

            session.wait_until(lambda: "NORMAL" in screen.display[-1], "editor ready for startup completion")
            send("type dot before indexing", b"3GA.")
            session.wait_until(lambda: requests() == ["early:"], "first completion returned empty")
            if change:
                send("change completion context", change)
                if case == "edited":
                    session.wait_until(lambda: requests() == ["early:", "early:p"], "new prefix attempted before readiness")
                else:
                    session.drain(0.15)
            assert not menu()
            (workspace / "release-startup").touch()
            session.wait_until(lambda: (workspace / "status-sent").exists(), "server published readiness")
            if case in ("unchanged", "edited"):
                session.wait_until(menu, "startup menu opened without another key")
            elif case == "still empty":
                session.wait_until(lambda: requests() == expected, "empty startup completion retried once")
            session.drain(0.35)
            assert requests() == expected, (case, requests())
            assert menu() == (case in ("unchanged", "edited"))
            send("quit", b"\x1b[27u:qa!\r")
            session.finish()
        finally:
            session.close()


def git_hunks(binary, root, trace, output):
    root.mkdir()
    nested = root / 'nested'
    nested.mkdir()
    file = nested / 'hunks [fixture].txt'
    original = [f'reference line {i:02}' for i in range(1, 41)]
    file.write_text('\n'.join(original) + '\n')

    def git(*args):
        return subprocess.check_output(['git', '-C', str(root), *args])

    git('init', '-q')
    git('add', '.')
    git('-c', 'user.name=Den Test', '-c', 'user.email=den@example.test', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'base', '-m', 'Replay commit body')
    lines = original.copy()
    lines[3] = 'first edit, ready to stage'
    # This addition is close enough to share a context diff with the first edit.
    lines[8:8] = ['newly added line']
    del lines[29]
    saved = '\n'.join(lines) + '\n'
    file.write_text(saved)
    screen = pyte.Screen(80, 20)
    stream = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        stream.feed(chunk)

    session = Session(file, binary=binary, rows=20, columns=80, on_output=receive)

    def send(label, data):
        trace.append({'phase': f'git hunks: {label}', 'input_hex': data.hex()})
        session.send(data)

    def wait(text):
        session.wait_until(lambda: any(text in row for row in screen.display), text)

    def caret_on(text):
        session.wait_until(lambda: text in screen.display[screen.cursor.y], f'caret on {text}')

    try:
        def signed(text, sign, color):
            for y, row in enumerate(screen.display[:-1]):
                at = row.find(sign + text)
                if at != -1 and screen.buffer[y][at].fg == color:
                    return True
            return False

        session.wait_until(lambda: signed('first edit, ready to stage', '┃', 'eed49f')
                           and signed('newly added line', '┃', 'a6da95'), 'Gitsigns glyphs and colors')
        send('first hunk', b']c')
        caret_on('first edit, ready to stage')
        send('next hunk', b']c')
        caret_on('newly added line')
        send('deletion hunk', b']c')
        caret_on('▁reference line 28')
        assert signed('reference line 28', '▁', 'ed8796')
        send('leave the deletion anchor untouched', b'dih')
        wait('No added or modified Git hunk')
        caret_on('▁reference line 28')
        send('previous two hunks', b'2[c')
        caret_on('first edit, ready to stage')
        source_caret = (screen.cursor.x, screen.cursor.y)
        send('preview the hunk', b'g/')
        wait('Hunk 1 of 3')
        wait('-reference line 04')
        wait('+first edit, ready to stage')
        assert (screen.cursor.x, screen.cursor.y) == source_caret
        assert not any('@@ ' in row for row in screen.display)
        for text, bg in [('-reference line 04', '48384b'), ('+first edit, ready to stage', '3b474a')]:
            y, x = next((y, row.index(text)) for y, row in enumerate(screen.display) if text in row)
            assert screen.buffer[y][x].bg == bg
        send('focus the open hunk preview', b'g/')
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) != source_caret
                           and 'Hunk 1 of 3' in screen.display[screen.cursor.y], 'caret on the preview title')
        send('move into the diff', b'jjl')
        session.wait_until(lambda: '+first edit, ready to stage' in screen.display[screen.cursor.y], 'caret moves inside diff')
        send('dismiss without moving the source caret', b'\x1b')
        session.wait_until(lambda: (screen.cursor.x, screen.cursor.y) == source_caret, 'Git preview restores source cursor')
        send('edit without saving', b'A unsaved\x1b')
        wait('┃first edit, ready to stage unsaved')
        send('preview the unsaved edit', b'g/')
        wait('+first edit, ready to stage unsaved')
        send('g. still reaches the stage command from a passive preview', b'g.')
        wait('Save before staging a Git hunk')
        assert not git('diff', '--cached')
        assert file.read_text() == saved
        send('undo the unsaved edit', b'u')
        wait('┃first edit, ready to stage')
        send('stage the first hunk', b'g.')
        wait('Git hunk staged')
        staged = git('diff', '--cached')
        assert b'+first edit, ready to stage\n' in staged
        assert b'newly added line' not in staged and b'-reference line 29' not in staged
        assert file.read_text() == saved
        wait(' first edit, ready to stage')
        wait('┃newly added line')
        send('remaining hunk is still reachable', b']c')
        caret_on('newly added line')
        send('stage the separate nearby addition', b'g.')
        session.wait_until(lambda: b'+newly added line\n' in git('diff', '--cached'), 'addition staged')
        assert b'-reference line 29' not in git('diff', '--cached')
        git('reset', '-q', 'HEAD', '--', str(file))
        wait('┃first edit, ready to stage')
        send('blame an unchanged row', b'gggl')
        wait('Git blame')
        wait('Den Test')
        assert (screen.cursor.x, screen.cursor.y) == (3, 0)
        send('open full blame instead of the short preview', b'gL')
        wait('Full Git blame')
        wait('Replay commit body')
        assert (screen.cursor.x, screen.cursor.y) == (3, 0)
        send('focus and dismiss full blame', b'gLq')
        session.wait_until(lambda: not any('Full Git blame' in row for row in screen.display), 'close full blame')
        send('reset selected hunk without saving', b']cg,')
        caret_on('reference line 04')
        assert not git('diff', '--cached')
        assert file.read_text() == saved
        send('undo the buffer-only reset', b'u')
        wait('┃first edit, ready to stage')
        send('stage all hunks in the current saved buffer', b'g>')
        wait('All buffer hunks staged')
        assert git('show', f':{file.relative_to(root)}') == saved.encode()
        assert file.read_text() == saved
        git('reset', '-q', 'HEAD', '--', str(file))
        wait('┃first edit, ready to stage')
        send('reset all unstaged hunks without saving', b'g<')
        wait('All unstaged buffer hunks reset')
        wait('reference line 04')
        assert not any('newly added line' in row for row in screen.display)
        assert not git('diff', '--cached')
        assert file.read_text() == saved
        send('undo the entire buffer reset in one edit', b'u')
        wait('first edit, ready to stage')
        wait('newly added line')
        send('quit', b':qa!\r')
        session.finish()
    finally:
        session.close()


def local_search(binary, root, trace, output):
    root.mkdir()
    subprocess.run(['git', 'init', '-q', str(root)], check=True)
    source = root / 'source.txt'
    source.write_text(''.join(f'{"Target" if i in (1, 5, 26) else "Filler"} row {i:02}\n'
                              for i in range(1, 41)))
    other = root / 'other.txt'
    other.write_text('start\nFindMe\nTARGET\n  Target\nother\n  Target\n')
    screen = pyte.Screen(60, 9)
    stream = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        stream.feed(chunk)

    session = Session(source, binary=binary, rows=9, columns=60, on_output=receive, cwd=root)

    def send(label, data):
        trace.append({'phase': f'local search: {label}', 'input_hex': data.hex()})
        session.send(data)

    def at(location):
        return screen.display[-1].lstrip().startswith('NORMAL') and screen.display[-1].rstrip().endswith(location)

    try:
        session.wait_until(lambda: at('1:1'), 'editor at top')
        send('select text at the top', b'viw')
        session.wait_until(lambda: 'VISUAL' in screen.display[-1], 'selection visible')
        send('search the selection', b'//')
        session.wait_until(lambda: at('5:1'), 'direct selection search lands on row 5')
        assert 'Target row 01' in screen.display[screen.cursor.y - 4], 'visible hit scrolled the viewport'
        send('jump to the offscreen selection match', b'viw//')
        session.wait_until(lambda: at('26:1'), 'direct selection search reveals row 26')
        send('wrap the selection search', b'viw//')
        session.wait_until(lambda: at('1:1'), 'direct selection search wraps to row 1')

        send('accept a case-sensitive Exact query', rb'/\CTarget' + b'\r')
        session.wait_until(lambda: at('5:1') and '2/3' in screen.display[-1], 'accepted local query')
        send('preview a different query', b'/Filler')
        session.wait_until(lambda: 'INSERT' in screen.display[-1] and '4/37' in screen.display[-1], 'live draft')
        send('cancel the draft', b'\x03')
        session.wait_until(lambda: at('5:1') and '2/3' in screen.display[-1], 'original match restored')
        send('open the files picker and filter it', b'sfother.txt')
        session.wait_until(lambda: 'Files' in '\n'.join(screen.display) and
                           'other.txt' in '\n'.join(screen.display), 'file picker filter')
        send('dismiss the picker', b'\x03')
        session.wait_until(lambda: at('5:1'), 'source after closing picker')
        send('live grep for an unrelated query', b'slFindMe')
        session.wait_until(lambda: any('other.txt:2' in row for row in screen.display), 'live grep result')
        send('open the grep result', b'\r')
        session.wait_until(lambda: at('2:1') and 'other.txt' in screen.display[-1], 'file at grep location')
        send('repeat accepted query in the new file', b'n')
        session.wait_until(lambda: at('4:3') and '1/2' in screen.display[-1], 'new file matches, not grep/picker/draft')
        send('reverse repeat wraps in the new file', b'N')
        session.wait_until(lambda: at('6:3') and '2/2' in screen.display[-1], 'wrapped reverse repeat')
        send('quit', b':qa\r')
        session.finish()
    finally:
        session.close()


def local_substitution(binary, root, trace, output):
    root.mkdir()
    source = root / 'substitute.txt'
    original = 'foo foo\nfoo bar foo\nfoo foo\nend\n'
    source.write_text(original)
    screen = pyte.Screen(80, 14)
    stream = pyte.ByteStream(screen)
    config = root / 'config'
    (config / 'den').mkdir(parents=True)
    (config / 'den' / 'theme.json').write_text(json.dumps(THEME))

    def receive(chunk):
        output.extend(chunk)
        stream.feed(chunk)

    env = {'XDG_STATE_HOME': str(root / 'state'), 'XDG_CONFIG_HOME': str(config)}
    session = Session(source, env, binary=binary, rows=14, columns=80, on_output=receive, cwd=root)

    def send(label, data):
        trace.append({'phase': f'local substitution: {label}', 'input_hex': data.hex()})
        session.send(data, drain=False)

    def wait(description, predicate):
        session.wait_until(predicate, description)

    def lines(*expected):
        return all(line in screen.display[y][:23] for y, line in enumerate(expected))

    def clean():
        return 'NORMAL' in screen.display[-1] and '[+]' not in screen.display[-1]

    try:
        wait('editor ready', lambda: clean() and lines('foo foo', 'foo bar foo'))
        send('preview replacement before the final delimiter or Enter', b':%s/foo/pea')
        wait('actual replacement in document cells', lambda: lines('pea foo', 'pea bar foo', 'pea foo'))
        send('preview g on every line', b'r/g')
        wait('updated projected text', lambda: lines('pear pear', 'pear bar pear', 'pear pear'))
        assert screen.buffer[0][2].bg == SEARCH, screen.display
        assert '[+]' not in screen.display[-1]
        assert source.read_text() == original

        send('cancel restores the original display', b'\x03')
        wait('original display', lambda: clean() and lines('foo foo', 'foo bar foo', 'foo foo'))
        send('submit and give two decisions in one write', b':%s/foo/pear/gc\ryn')
        wait('third decision with the original text still intact',
             lambda: '3/6' in screen.display[-1] and 'y replace' in screen.display[-1]
             and lines('foo foo', 'foo bar foo'))
        assert screen.buffer[1][2].bg == SEARCH
        assert screen.buffer[0][2].bg != SEARCH
        send('cancel the entire confirmation batch', b'\x1b[27u')
        wait('unchanged after a tentative y', lambda: clean() and lines('foo foo', 'foo bar foo'))

        send('submit, skip one, and accept remaining hits in one write', b':%s/foo/pear/gc\ryna')
        wait('only the chosen edits committed',
             lambda: lines('pear foo', 'pear bar pear', 'pear pear') and '[+]' in screen.display[-1])
        assert source.read_text() == original
        send('one undo restores the entire batch', b'u')
        wait('one undo', lambda: clean() and lines('foo foo', 'foo bar foo', 'foo foo'))

        send('commit, undo and submit a different command in one write', b':%s/foo/pear/g\ru:s/foo/PLUM/\r')
        wait('ordered edits, undo and next command', lambda: lines('PLUM foo', 'foo bar foo'))
        send('undo the current-line change', b'u')
        wait('restored fixture', lambda: clean() and lines('foo foo', 'foo bar foo'))
        send('submit a local search', b'/foo\r')
        wait('accepted local search', lambda: clean() and '/6' in screen.display[-1])
        send('reuse the accepted search', b':%s//lime/g\r')
        wait('search reused', lambda: lines('lime lime', 'lime bar lime', 'lime lime'))
        send('undo and open the Visual colon prompt', b'uggVj:')
        wait('prefilled Visual range',
             lambda: any(":'<,'>" in row for row in screen.display) and lines('foo foo', 'foo bar foo'))
        send('substitute only the two Visual lines', b's/foo/tan/g\r')
        wait('whole Visual lines', lambda: lines('tan tan', 'tan bar tan', 'foo foo') and '[+]' in screen.display[-1])

        send('explicitly save and quit', b':wq\r')
        session.finish()
        assert source.read_text() == 'tan tan\ntan bar tan\nfoo foo\nend\n'
    finally:
        session.close()


def quickfix_window(binary, root, trace, output):
    root.mkdir()
    subprocess.run(['git', 'init', '-q', str(root)], check=True)
    source = root / 'source.txt'
    source.write_text('SOURCE WINDOW\n')
    result = root / 'result.txt'
    result.write_text('task first\nheading\ntask second\n')
    screen = pyte.Screen(100, 24)
    stream = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        stream.feed(chunk)

    session = Session(source, binary=binary, rows=24, columns=100, on_output=receive)

    def send(label, data):
        trace.append({'phase': f'quickfix window: {label}', 'input_hex': data.hex()})
        session.send(data)

    def wait(description, predicate):
        session.wait_until(predicate, description)

    try:
        wait('source file', lambda: any('SOURCE WINDOW' in row for row in screen.display))
        send('project search', b's/task\r')
        wait('search results', lambda: any('result.txt:1' in row for row in screen.display))
        send('pin results', b'\x11')
        wait('pinning opens and focuses the list', lambda: '[Quickfix List]' in screen.display[-1])
        assert any('SOURCE WINDOW' in row for row in screen.display)
        send('select second result', b'j')
        wait('buffer caret on second entry', lambda: 'result.txt|3 col 1|' in screen.display[screen.cursor.y])
        send('land in file and keep list open', b'\r')
        wait('file focus with quickfix still visible', lambda: screen.display[-1].lstrip().startswith('NORMAL')
             and 'task second' in screen.display[screen.cursor.y]
             and any('result.txt|3 col 1|' in row for row in screen.display))
        send('focus widget again and remove both entries', b'\x1b[106;5udddd')
        wait('last removal closes list', lambda: screen.display[-1].lstrip().startswith('NORMAL')
             and not any('result.txt|' in row for row in screen.display))
        assert result.read_text() == 'task first\nheading\ntask second\n'
        send('quit', b':q\r')
        session.finish()
    finally:
        session.close()


def embedded_shells(binary, root, trace, output):
    root.mkdir()
    root = root.resolve()
    a, b = root / 'alpha', root / 'beta'
    for project in (a, b):
        project.mkdir()
        subprocess.run(['git', 'init', '-q', str(project)], check=True)
    first, second = a / 'first.txt', b / 'second.txt'
    first.write_text('ALPHA EDITOR\n')
    second.write_text('BETA EDITOR\n')
    shell = root / 'test shell'
    shell.write_text("#!/bin/sh\nexport PS1='DENPTY> '\nexec /bin/sh\n")
    shell.chmod(0o700)
    config = a / 'config' / 'den'
    config.mkdir(parents=True)
    (config / 'config.toml').write_text(f'shell = {json.dumps(str(shell), ensure_ascii=False)}\n')
    screen = pyte.Screen(100, 30)
    stream = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        stream.feed(chunk)

    session = Session(first, binary=binary, rows=30, columns=100, on_output=receive,
                      extra_env={'ENV': '', 'BASH_ENV': ''})
    leave_input = b'\x1b[47;5u'
    editor_status = f'NORMAL  {first.name} '

    def wait(text):
        session.wait_until(lambda: any(text in row for row in screen.display), text)

    def wait_line(text):
        session.wait_until(lambda: any(text == row.strip() for row in screen.display), text)

    def send(label, data):
        trace.append({'phase': f'embedded shell: {label}', 'input_hex': data.hex()})
        session.send(data)

    try:
        wait('ALPHA EDITOR')
        send('show the bottom shell and enter input', leave_input)
        wait('TERMINAL INPUT  [Shell')
        wait('DENPTY>')
        assert any('ALPHA EDITOR' in row for row in screen.display[:18])
        assert any('DENPTY>' in row for row in screen.display[18:-1])
        send('type immediately without i', b"BOTTOM=RETAINED; printf 'START-%s\\n' \"$BOTTOM\"\r")
        wait_line('START-RETAINED')
        for cursor in (6, 3, 2, 4):
            before = len(session.output)
            sequence = f'\x1b[{cursor} q'.encode()
            send(f'program requests cursor style {cursor}', f"printf '\\033[{cursor} q'\r".encode())
            session.wait_for(sequence, since=before)
        before = len(session.output)
        send('inspect output without hiding the window', b'\x1c\x0e')
        wait('NORMAL  [Shell')
        session.wait_for(b'\x1b[2 q', since=before)
        assert any('DENPTY>' in row for row in screen.display[:-1])
        send('focus the editor', b'\x1b[107;5u')
        wait(editor_status)
        before = len(session.output)
        send('refocus the shell and type without a separate i',
             b"\x1b[106;5uprintf 'AUTO-%s\\n' \"$BOTTOM\"\r")
        session.wait_for(b'\x1b[4 q', since=before)
        wait_line('AUTO-RETAINED')
        wait('TERMINAL INPUT')
        send('hide the bottom shell while the top editor has focus', b'\x1b[107;5u' + leave_input)
        session.wait_until(lambda: editor_status in screen.display[-1]
                           and not any('DENPTY>' in row for row in screen.display[:-1]), 'bottom shell hidden')
        send('show the same shell using legacy Ctrl-underscore', b'\x1f')
        wait_line('START-RETAINED')
        wait('TERMINAL INPUT  [Shell')
        send('type without i after reopening', b"printf 'STILL-%s\\n' \"$BOTTOM\"\r")
        wait_line('STILL-RETAINED')
        send('hide the bottom shell directly from input', leave_input)
        wait(editor_status)
        send('reopen and fail the bottom shell', leave_input)
        wait('TERMINAL INPUT  [Shell')
        send('exit nonzero after writing output', b"printf 'FAIL-%s\\n' 42; exit 7\r")
        wait('Exited with code 7')
        wait_line('FAIL-42')
        send('restart the failed shell', b':restart\r')
        wait('TERMINAL INPUT  [Shell')
        wait('DENPTY>')
        send('hide the restarted shell', leave_input)
        wait(editor_status)
        send('open a shell buffer in the same window', b':term\r')
        wait('TERMINAL INPUT  [Shell')
        wait('DENPTY>')
        assert not any('ALPHA EDITOR' in row for row in screen.display)
        pid_file = root / 'shell.pid'
        gate = root / 'output.ready'
        send('start a background job that will write during a Visual selection',
             (f"printf '%s\\n' \"$$\" > {shlex.quote(str(pid_file))}; V=RETAINED; "
              "printf '\\033[1;3;4;38;2;255;153;51;48;2;32;48;80mSELECT%s word\\033[0m\\n' ME; "
              f"(while [ ! -f {shlex.quote(str(gate))} ]; do sleep .05; done; "
              "printf 'LIVE-%s\\n' OUTPUT) &\r").encode())
        wait_line('SELECTME word')
        row = next(i for i, line in enumerate(screen.display) if line.strip() == 'SELECTME word')
        styled = screen.buffer[row][0]
        assert (styled.fg, styled.bg) == ('ff9933', '203050')
        assert styled.bold and styled.italics and styled.underscore
        body = [tuple(screen.buffer[y][x] for x in range(screen.columns)) for y in range(screen.lines - 1)]
        send('leave terminal input without changing any canvas cells', leave_input)
        wait('NORMAL  [Shell')
        assert body == [tuple(screen.buffer[y][x] for x in range(screen.columns)) for y in range(screen.lines - 1)]
        send('search the unchanged terminal output', b'/SELECTME\r')
        session.wait_until(lambda: screen.display[screen.cursor.y].strip().startswith('SELECTME word'),
                           'search caret at the output row')
        send('select the matched word', b'0viw')
        wait('VISUAL  [Shell')
        gate.touch()
        wait('LIVE-OUTPUT')
        assert 'VISUAL  [Shell' in screen.display[-1]
        assert screen.buffer[row][0].fg == styled.fg
        assert screen.buffer[row][0].bg != styled.bg
        assert screen.buffer[row][9].bg == styled.bg
        send('yank the same selection and switch to the file buffer', b'y:bn\r')
        wait(editor_status)
        send('put the terminal yank into the file', b'p')
        wait('ASELECTMELPHA EDITOR')
        send('undo the test put and switch back to the shell buffer', b'u:bp\r')
        wait('NORMAL  [Shell')
        send('resume input and prove the original job survived', b"iprintf 'VALUE-%s\\n' \"$V\"\r")
        wait_line('VALUE-RETAINED')
        send('move a styled search target into actual scrollback',
             b"printf '\\033[1;38;2;255;153;51;48;2;32;48;80mSCROLL-%s sample\\033[0m\\n' ANCHOR; seq 1 60\r")
        wait_line('60')
        send('leave input with the legacy Ctrl-slash byte and search', b'\x1f/SCROLL-ANCHOR\r')
        wait('NORMAL  [Shell')
        session.wait_until(lambda: any(row.startswith('SCROLL-ANCHOR sample') for row in screen.display[:-1]), 'retained row found')
        row = next(i for i, line in enumerate(screen.display) if line.startswith('SCROLL-ANCHOR sample'))
        cell = screen.buffer[row][14]
        assert (cell.fg, cell.bg, cell.bold) == ('ff9933', '203050', True)
        send('resume terminal input', b'i')
        wait('TERMINAL INPUT')
        screen.resize(lines=22, columns=90)
        fcntl.ioctl(session.master, termios.TIOCSWINSZ, struct.pack('HHHH', 22, 90, 0, 0))
        os.kill(session.child.pid, signal.SIGWINCH)
        session.drain(.25)
        send('confirm the PTY uses the pane size below the buffer row', b'stty size\r')
        wait_line('20 90')
        send('close the buffer and its shell', leave_input + b':bd\r')
        wait(editor_status)
        def closed():
            try:
                os.kill(int(pid_file.read_text()), 0)
            except ProcessLookupError:
                return True
            return False
        session.wait_until(closed, 'closed terminal buffer stopped its shell')
        send('bookmark the source and open the project shell in its window', b'mmmg')
        wait('TERMINAL INPUT  [Shell')
        wait('DENPTY>')
        assert not any('ALPHA EDITOR' in row for row in screen.display)
        send('check the project directory and set project-local state',
             (f"[ \"$(pwd -P)\" = {shlex.quote(str(a))} ] && "
              "{ PROJ=ALPHA; printf 'SLOT-%s\\n' \"$PROJ\"; }\r").encode())
        wait_line('SLOT-ALPHA')
        send('open the bookmarked source in the same window', leave_input + b'ma')
        wait(editor_status)
        wait('ALPHA EDITOR')
        send('reopen the project shell without starting a new one', b'mg')
        wait('TERMINAL INPUT')
        send('prove the project shell survived', b"printf 'SAME-%s\\n' \"$PROJ\"\r")
        wait_line('SAME-ALPHA')
        session.wait_until(lambda: screen.display[screen.cursor.y].strip() == 'DENPTY>',
                           'cursor at the empty project shell prompt')
        send('exit the project shell with Ctrl-D at its prompt', b'\x04')
        wait(editor_status)
        wait('ALPHA EDITOR')
        send('confirm the exited shell is no longer the alternate buffer', b'\x1e')
        wait('No alternate buffer')
        send('open a new project shell after the old buffer was closed', b'mg')
        wait('TERMINAL INPUT')
        wait('DENPTY>')
        send('confirm that the new shell has no state from the old one',
             b"printf 'SESSION-%s\\n' \"${PROJ:-FRESH}\"\r")
        wait_line('SESSION-FRESH')
        pid_file.unlink()
        send('start a foreground job', f'echo $$ > {shlex.quote(str(pid_file))}; sleep 30\r'.encode())
        session.wait_until(pid_file.exists, 'shell started the foreground job')
        send('quit directly from Terminal Input', b'\x1c\x11')  # Ctrl-\ Ctrl-q
        session.finish()
        assert closed(), 'quitting Den did not stop the live shell'
    finally:
        session.close()


def health_and_yank(binary, root, trace, output):
    root.mkdir()
    source = root / "sample.txt"
    source.write_text("alpha beta\nsecond row\n")
    tools = root / "bin"
    tools.mkdir()
    formatter = tools / "rustfmt"
    invoked = root / "formatter-ran"
    formatter.write_text(f"#!/bin/sh\n: > {shlex.quote(str(invoked))}\n")
    formatter.chmod(0o700)
    theme = root / "config" / "den" / "theme.json"
    theme.parent.mkdir(parents=True)
    theme.write_text(json.dumps({"picker_selection": "#AABBCC"}))
    pulse = []

    def observe(screen):
        cells = screen.cells(2, 0, 6)
        if "".join(cell.data for cell in cells) == "alpha ":
            highlighted = [cell.bg.lower() == "aabbcc" for cell in cells]
            if highlighted == [True] * 5 + [False]:
                pulse.append(True)
            elif pulse and not any(highlighted):
                pulse.append(False)

    screen = DenScreen(observe, columns=100)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    session = Session(source, {"PATH": str(tools)}, binary=binary, rows=ROWS, columns=100, on_output=receive)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"yiw", drain=False)
        session.wait_until(lambda: pulse and pulse[-1] is False, "exact yank region and timer-driven restoration")
        trace.append({"phase": "yank without more input", "highlight_then_clear": True})
        session.send(b"s", drain=False)
        session.wait_until(lambda: any("sf  Find Git files" in row for row in screen.display),
                           "paused shortcut prefix suggests continuations")
        session.send(b"F", drain=False)
        session.wait_until(lambda: any(":health rg" in row for row in screen.display),
                           "missing ripgrep includes a targeted health command")
        session.send(b"\x03:messages\r", drain=False)
        session.wait_until(lambda: "MESSAGES" in screen.display[-1]
                           and any(":health rg" in row for row in screen.display),
                           "recall missing tool after dismissing picker")
        session.send(b"q:health rg\r", drain=False)
        session.wait_until(lambda: "HEALTH" in screen.display[-1]
                           and any("Missing  rg" in row for row in screen.display)
                           and all("rustfmt" not in row for row in screen.display),
                           "targeted health report")
        session.send(b"q", drain=False)
        session.send(b":health\r", drain=False)
        session.wait_until(lambda: "HEALTH" in screen.display[-1]
                           and any("Found    rustfmt" in row for row in screen.display)
                           and any("Missing  rg" in row for row in screen.display), "external tool report")
        assert not invoked.exists(), "tool health must not invoke the formatter"
        session.send(b"q", drain=False)
        session.wait_until(lambda: "NORMAL" in screen.display[-1] and "alpha beta" in screen.display[0],
                           "return from health report")
        session.send(b":q\r")
        session.finish()
        assert source.read_text() == "alpha beta\nsecond row\n"
    finally:
        session.close()

    screen = pyte.Screen(32, 8)
    parser = pyte.ByteStream(screen)
    session = Session(source, {"PATH": str(tools)}, binary=binary, rows=8, columns=32,
                      on_output=receive, cwd=root)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"sF", drain=False)
        session.wait_until(lambda: any(":health rg" in row for row in screen.display),
                           "compact picker leaves room for the health command")
        session.send(b"\x03:health rg\r", drain=False)
        session.wait_until(lambda: "HEALTH" in screen.display[-1]
                           and any("Missing  rg" in row for row in screen.display)
                           and any(":e PATH" in row for row in screen.display),
                           "compact health report wraps the fallback")
        session.send(b"q/second\r", drain=False)
        session.wait_until(lambda: "NORMAL" in screen.display[-1] and screen.cursor.y == 1,
                           "local search recovers from missing project search")
        session.send(b":q\r")
        session.finish()
        trace.append({"phase": "missing ripgrep in a 32x8 terminal", "fallback": "local search"})
    finally:
        session.close()


def feedback_handoff(binary, root, output):
    repo = root / 'repo'
    repo.mkdir(parents=True)
    source = repo / 'draft.md'
    source.write_text('original draft\n')

    def git(*args):
        subprocess.run(['git', '-C', str(repo), *args], check=True)

    git('init', '-q')
    git('add', '--', source.name)
    git('-c', 'user.name=Den Test', '-c', 'user.email=den@example.test',
        '-c', 'commit.gpgsign=false', 'commit', '-qm', 'base')

    screen = pyte.Screen(64, 14)
    parser = pyte.ByteStream(screen)

    def receive(chunk):
        output.extend(chunk)
        parser.feed(chunk)

    env = {'XDG_STATE_HOME': str(root / 'state'), 'XDG_CONFIG_HOME': str(root / 'config')}
    session = Session(source, env, binary=binary, rows=14, columns=64, on_output=receive)

    def visible(text):
        return any(text in row for row in screen.display)

    def wait(text):
        session.wait_until(lambda: visible(text), text)

    try:
        wait('NORMAL')
        session.send(b'ccmy draft\x03', drain=False)
        wait('[+]')
        source.write_text('their draft\n')
        session.send(b':w\r', drain=False)
        wait('Save failed:')
        session.send(b':compare\r', drain=False)
        wait('m Keep mine')
        assert not visible('Save failed:'), screen.display
        session.send(b'\x03:messages\r', drain=False)
        wait('MESSAGES')
        assert visible('Save failed:'), screen.display

        session.send(b'qu', drain=False)
        session.wait_until(lambda: 'NORMAL  draft.md' in screen.display[-1]
                           and '[+]' not in screen.display[-1], 'clean status after undo')
        session.send(b' ga', drain=False)
        wait('Project changes staged from disk')
        session.send(b':gitdiffall --staged\r', drain=False)
        wait('Staged changes')
        assert not visible('Project changes staged from disk'), screen.display
        wait('their draft')
        session.send(b'\x03:qa!\r')
        session.finish()
    finally:
        session.close()


def main():
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--binary", default="target/debug/den")
    args.add_argument("--artifacts", type=Path, help="failure output directory (default: a new temporary directory)")
    options = args.parse_args()
    trace, output = [], bytearray()
    try:
        with tempfile.TemporaryDirectory(prefix="den-replay-") as directory:
            highlighting(options.binary, Path(directory), trace, output)
            active_indent_guide(options.binary, Path(directory) / "indent-guides", trace, output)
            health_and_yank(options.binary, Path(directory) / "health-yank", trace, output)
            feedback_handoff(options.binary, Path(directory) / "feedback-handoff", output)
            local_search(options.binary, Path(directory) / "local-search", trace, output)
            local_substitution(options.binary, Path(directory) / "local-substitution", trace, output)
            semantic_overlay(options.binary, Path(directory) / "semantic", trace, output)
            python_semantic_overlay(options.binary, Path(directory) / "python-semantic", output)
            diagnostics_overlay(options.binary, Path(directory) / "diagnostics", trace, output)
            completion_menu(options.binary, Path(directory), trace, output)
            rust_completion(options.binary, Path(directory) / "rust-completion", trace, output)
            startup_completion(options.binary, Path(directory) / "startup-completion", trace, output)
            embedded_shells(options.binary, Path(directory) / "shells", trace, output)
            git_hunks(options.binary, Path(directory) / "git-hunks", trace, output)
            quickfix_window(options.binary, Path(directory) / "quickfix-window", trace, output)
    except Exception:
        artifacts = options.artifacts or Path(tempfile.mkdtemp(prefix="den-replay-failure-"))
        artifacts.mkdir(parents=True, exist_ok=True)
        (artifacts / "sample.rs").write_text(SOURCE)
        (artifacts / "indent.txt").write_text(INDENT_SOURCE)
        (artifacts / "theme.json").write_text(json.dumps(THEME, indent=2))
        (artifacts / "semantic.rs").write_text(SEMANTIC_SOURCE)
        (artifacts / "semantic-theme.json").write_text(json.dumps(SEMANTIC_THEME, indent=2))
        (artifacts / "terminal.ansi").write_bytes(output)
        (artifacts / "trace.jsonl").write_text("".join(json.dumps(row) + "\n" for row in trace))
        print(f"Reproduction artifacts: {artifacts.resolve()}", flush=True)
        raise
    print("PTY replay: colors survived edits; tool health and yank expiry worked; local search kept its viewport and repeated across files; Ex substitution previewed inline, scoped edits and kept confirmation atomic; Rust and Python semantic tokens, gd preemption, and server refresh worked; highlights, toasts, LSP progress, diagnostics, and completion toggled; embedded shells retained state, resized, and exited cleanly; Git hunk signs, navigation, preview and selective staging OK")


if __name__ == "__main__":
    main()
