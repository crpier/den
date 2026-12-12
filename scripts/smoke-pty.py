#!/usr/bin/env python3
"""Exercise the real binary through a controlling PTY on Linux/macOS. No GUI needed."""
import base64
import errno
import fcntl
from functools import partial
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
from threading import Thread

from pty_session import Session as PtySession

BINARY = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/den").resolve()
Session = partial(PtySession, binary=BINARY)


def quit_after_save(session, command=b":qa\r"):
    # The disk assertion can observe the rename before Den receives the save
    # completion. Quitting is safely refused during that interval.
    for _ in range(10):
        if session.child.poll() is not None:
            break
        try:
            session.send(command)
        except OSError as error:
            # Darwin can revoke the PTY between poll and the retry write.
            # finish() still checks the exit code and terminal restoration.
            if error.errno != errno.EIO:
                raise
            break
    session.finish()


# A fast picker reply can arrive between events from a single terminal write.
# A dirty origin makes accidental force-quit observable even without saving it.
for accept in (b"\r", b"\x13", b"\x16"):
    with tempfile.TemporaryDirectory(prefix="den-picker-handoff-") as directory:
        root = Path(directory)
        origin = root / "origin.txt"
        target = root / "target.txt"
        origin.write_text("ORIGIN_FIRST\norigin second\n")
        target.write_text("TARGET_FIRST\ntarget second\n")
        session = Session(origin, rows=18, columns=80, cwd=root)
        try:
            session.wait_for(b"ORIGIN_FIRST")
            session.send(b"iDIRTY \x1b[27usF")
            filtered = len(session.output)
            session.send(b"\x1b[200~target.txt\x1b[201~")
            session.wait_for(b"mtarget.txt\x1b", since=filtered)  # Wait for the styled result, not the query.
            before = len(session.output)
            session.send(accept + b"ddQ", drain=False)
            # The preview can paint TARGET_FIRST after Enter but before the
            # file lands. An Escape in the edit below would cancel that open.
            session.wait_for(b" NORMAL  target.txt", since=before)
            assert session.child.poll() is None, session.output[-3000:]
            session.send(b"iAFTER \x1b[27u:w\r")
            session.wait_until(
                lambda: target.read_text() == "AFTER TARGET_FIRST\ntarget second\n",
                "save the first intentional edit after the picker handoff",
            )
            quit_after_save(session, b":qa!\r")  # The origin remains intentionally dirty.
            assert origin.read_text() == "ORIGIN_FIRST\norigin second\n"
            assert target.read_text() == "AFTER TARGET_FIRST\ntarget second\n"
        finally:
            session.close()

# Don't wait for discovery or filtering between the query and acceptance.
# The resumed picker must also rebuild its source before accepting.
with tempfile.TemporaryDirectory(prefix="den-picker-early-") as directory:
    root = Path(directory)
    origin = root / "origin.txt"
    target = root / "target.txt"
    origin.write_text("ORIGIN_EARLY\n")
    target.write_text("TARGET_EARLY\n")
    session = Session(origin, rows=9, columns=80, cwd=root)
    try:
        session.wait_for(b"ORIGIN_EARLY")
        session.send(b"sFtarget.txt\r", drain=False)
        session.wait_for(b"TARGET_EARLY")
        before = len(session.output)
        session.send(b":e origin.txt\r")
        session.wait_for(b" NORMAL  origin.txt", since=before)
        before = len(session.output)
        session.send(b"sr\r", drain=False)
        session.wait_for(b" NORMAL  target.txt", since=before)
        quit_after_save(session)
    finally:
        session.close()

with tempfile.TemporaryDirectory(prefix="den-follow-file-") as directory:
    source = Path(directory) / "source.txt"
    target = Path(directory) / "target.txt"
    source.write_text("target.txt:2:7\nSOURCE_MARKER\n")
    target.write_text("PRELUDE\n  destination\nlast\n")
    session = Session(source, rows=12, columns=70)
    try:
        session.wait_for(b"SOURCE_MARKER")
        session.send(b"gFddQ", drain=False)
        session.wait_for(b"destination")
        session.send(b"iVISIT \x1b[27u:w\r")
        session.wait_until(
            lambda: target.read_text() == "PRELUDE\n  destVISIT ination\nlast\n",
            "save at the referenced line and column seven after draining the open burst",
        )
        before = len(session.output)
        session.send(b"\x0f")
        session.wait_for(b"SOURCE_MARKER", since=before)
        quit_after_save(session)
        assert source.read_text() == "target.txt:2:7\nSOURCE_MARKER\n"
    finally:
        session.close()

with tempfile.TemporaryDirectory(prefix="den-open-marked-") as directory:
    root = Path(directory)
    origin = root / "origin.txt"
    origin.write_text("ORIGIN_KEEP\n")
    (root / "pair-a.txt").write_text("ALPHA_BUFFER\n")
    (root / "pair-b.txt").write_text("BRAVO_BUFFER\n")
    session = Session(origin, rows=9, columns=80)
    try:
        session.wait_for(b"ORIGIN_KEEP")
        session.send(b"iDIRTY \x1b[27usF")
        session.send(b"\x1b[200~pair-\x1b[201~")
        session.wait_for(b"b.txt")
        session.send(b"\x1b[9u\x1b[9u")
        session.wait_for(b"marked")
        before = len(session.output)
        session.send(b"\rddQ", drain=False)
        session.wait_for(b"ALPHA_BUFFER", since=before)
        before = len(session.output)
        session.send(b"]b")
        session.wait_for(b"BRAVO", since=before)  # _BUFFER was already on screen.
        session.send(b":qa!\r")
        session.finish()
        assert origin.read_text() == "ORIGIN_KEEP\n"
        assert (root / "pair-a.txt").read_text() == "ALPHA_BUFFER\n"
    finally:
        session.close()

with tempfile.TemporaryDirectory(prefix="den-pin-files-") as directory:
    root = Path(directory)
    origin = root / "origin.txt"
    target = root / "pin target.txt"
    origin.write_text("ORIGIN_KEEP\norigin second\n")
    target.write_text("PINNED_TARGET\n")
    # The generated Quickfix row shows an absolute path before its coordinates.
    columns = max(80, len(os.fsencode(target.resolve())) + 24)
    session = Session(origin, rows=9, columns=columns)
    try:
        session.wait_for(b"ORIGIN_KEEP")
        session.send(b"iDIRTY \x1b[27usF\x14\x14")  # Exact highlights the space too.
        session.send(b"\x1b[200~pin target\x1b[201~")
        session.wait_for(b"mpin target\x1b")  # Styled match in the results, not the prompt.
        before = len(session.output)
        session.send(b"\x11ddQ", drain=False)
        session.wait_for(b"Pinned", since=before)
        session.wait_for(b"1 col 1", since=before)  # Fresh generated row, not the picker label.
        assert session.child.poll() is None
        session.send(b"Q:w\r")
        session.wait_until(lambda: origin.read_text() == "DIRTY ORIGIN_KEEP\norigin second\n", "only the fresh save reached the unchanged origin")
        before = len(session.output)
        session.send(b"]q")
        session.wait_for(b"PINNED_TARGET", since=before)
        before = len(session.output)
        session.send(b"\x11")  # Reopen Quickfix; destination is loaded.
        session.wait_for(b"1 col 1", since=before)
        session.send(b"\rddQ", drain=False)
        session.drain(0.2)
        assert session.child.poll() is None
        # A leaked dd would leave unsaved changes and make :qa refuse.
        assert target.read_text() == "PINNED_TARGET\n"
        quit_after_save(session)
    finally:
        session.close()

with tempfile.TemporaryDirectory(prefix="den-loaded-picker-handoff-") as directory:
    root = Path(directory)
    origin = root / "origin.txt"
    target = root / "target.txt"
    origin_text = "ORIGIN_FIRST\nORIGINBOUNDARY\n"
    origin.write_text(origin_text)
    target.write_text("TARGET_FIRST\nSECONDDEST\n")
    session = Session(origin, rows=9, columns=80, cwd=root)  # No preview at this height.
    try:
        session.wait_for(b"ORIGIN_FIRST")
        session.send(b":e target.txt\r")
        session.wait_for(b"SECONDDEST")
        returned = len(session.output)
        session.send(b":e origin.txt\r")
        # The guarded reopen can take longer than one drain. Do not start the
        # picker burst while the command open still owns input, or match the
        # target path that the earlier command prompt already printed.
        session.wait_for(b"ORIGINBOUNDARY", since=returned)
        picking = len(session.output)
        session.send(b"iDIRTY \x1b[27us ")
        session.wait_for(b"Buffers", since=picking)
        filtered = len(session.output)
        session.send(b"\x1b[200~target.txt\x1b[201~")
        session.wait_for(b"mtarget.txt\x1b", since=filtered)  # Highlighted result, not command history.
        visible = bytearray()
        def insert_when_destination_is_drawn(chunk):
            visible.extend(chunk)
            if b"SECONDDEST" in visible:
                session.on_output = None
                session.send(b"i", drain=False)
        session.on_output = insert_when_destination_is_drawn
        accepting = len(session.output)
        session.send(b"\rddQ", drain=False)
        session.wait_for(b"SECONDDEST", since=accepting)
        session.send(b"Q\x1b[27u:w\r")
        session.wait_until(lambda: target.read_text() == "QTARGET_FIRST\nSECONDDEST\n",
                           "save the first intentional edit in the loaded target")
        quit_after_save(session, b":qa!\r")
        assert origin.read_text() == origin_text
        assert target.read_text() == "QTARGET_FIRST\nSECONDDEST\n"
    finally:
        session.close()

with tempfile.TemporaryDirectory(prefix="den-close-choice-burst-") as directory:
    root = Path(directory)
    home, one, two = (root / name for name in ("home.txt", "one-target.txt", "two-target.txt"))
    home.write_text("HOME_KEEP\n")
    one.write_text("ONE_KEEP\n")
    two.write_text("TWO_KEEP\nZEBRA_READY\n")
    session = Session(home, rows=18, columns=80)
    try:
        session.wait_for(b"HOME_KEEP")
        session.send(f":tabnew {one}\r".encode())
        session.wait_for(b"ONE_KEEP")
        session.send(b"iUNSAVED \x1b[27u")
        session.send(f":e {two}\r".encode())
        session.wait_for(b"ZEBRA_READY")
        session.send(b"iUNSAVED \x1b[27u")
        session.send(b":tabclose\rddx")
        session.wait_for(b"Discard")
        session.send(b"ddx", drain=False)
        session.drain(0.2)
        # Two Cancel keys in one write still cancel once; the suffix cannot
        # reach the editor when the confirmation disappears. Wait for the
        # editor caret to return before the next, intentional command.
        canceled = len(session.output)
        session.send(b"\x1b[27u\x1b[27uddQ")
        session.wait_for(b"\x1b[?25h", since=canceled)
        session.send(b":w\r")
        session.wait_until(lambda: two.read_text() == "UNSAVED TWO_KEEP\nZEBRA_READY\n",
                           "save the active buffer before switching")
        session.send(b"[b:w\r")
        session.wait_until(lambda: one.read_text() == "UNSAVED ONE_KEEP\n",
                           "save the previous buffer")
        quit_after_save(session, b":qa!\r")
        assert home.read_text() == "HOME_KEEP\n"
        assert one.read_text() == "UNSAVED ONE_KEEP\n"
        assert two.read_text() == "UNSAVED TWO_KEEP\nZEBRA_READY\n"
    finally:
        session.close()

for action, marker, opened in (
    (b":tabnew target.txt\r", b"ZEBRA_READY", True),
    (b":e invalid.txt\r", b"Cannot open document", False),
    (b"9gt", b"No such tab", False),
    (b"10001gt", b"Count exceeds 10000", False),
    (b"101\x17100l", b"Count exceeds 10000", False),
    (b"100\x17101v", b"Count exceeds 10000", False),
    (b":tabclose\r", b"Cannot close the last tab", False),
    (b"\x1e", b"No alternate buffer", False),
):
    with tempfile.TemporaryDirectory(prefix="den-direct-open-burst-") as directory:
        root = Path(directory)
        origin = root / "origin.txt"
        target = root / "target.txt"
        origin.write_text("ORIGIN_KEEP\norigin second\n")
        target.write_text("TARGET_KEEP\ntarget second\nZEBRA_READY\n")
        (root / "invalid.txt").write_bytes(b"\xff")
        if action.startswith(b":") and b" " in action:
            command, operand = action.rstrip(b"\r").split(b" ")
            action = command + b" " + os.fsencode(root / os.fsdecode(operand)) + b"\r"
        session = Session(origin, rows=18, columns=80)
        try:
            session.wait_for(b"ORIGIN_KEEP")
            if b"\x17" in action:
                session.send(b"\x17v")
            session.send(action + b"ddQ", drain=False)
            session.wait_for(marker)
            if action == b"10001gt":
                session.drain(0.2)  # The count warning can precede the command boundary.
            session.send(b"iAFTER \x1b[27u:w\r")
            expected_origin = ("" if opened else "AFTER ") + "ORIGIN_KEEP\norigin second\n"
            expected_target = ("AFTER " if opened else "") + "TARGET_KEEP\ntarget second\nZEBRA_READY\n"
            session.wait_until(lambda: origin.read_text() == expected_origin
                               and target.read_text() == expected_target,
                               "save only the intended edit after the open burst")
            quit_after_save(session, b":qa!\r")
        finally:
            session.close()

with tempfile.TemporaryDirectory(prefix="den-smoke-") as directory:
    path = Path(directory) / "example.txt"
    path.write_bytes(b"original\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"i")
        session.wait_for(b"INSERT")
        session.send("hello 👩‍💻 ".encode())
        session.send(b"\x1b[27u")  # Enhanced Escape, without timing ambiguity.
        session.send(b"u")
        session.send(b"\x12")  # Ctrl-r: redo the insertion.
        # Resize the real PTY, including a tiny size, then restore it.
        for rows, cols in [(2, 2), (20, 80)]:
            fcntl.ioctl(session.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
            os.kill(session.child.pid, signal.SIGWINCH)
            session.drain()
        session.send(b":wq\r")
        session.finish()
        assert path.read_bytes() == "hello 👩‍💻 original\r\n".encode(), path.read_bytes()
    finally:
        session.close()

    # Remember both the file left via :e and the active file at exit, without saving.
    cursors = path.parent / "cursor-fixture"
    cursors.mkdir()
    resume_a = cursors / "first.txt"
    resume_b = cursors / "second.txt"
    resume_a.write_bytes("start\r\na👩‍💻z\r\nend".encode())
    resume_b.write_bytes(b"start\nmid\nlast")
    session = Session(resume_a)
    try:
        session.wait_for(b"NORMAL")
        session.send(f"j2l:e {resume_b}\r".encode())
        session.wait_for(b"last")
        session.send(b"2jl:q\r")
        session.finish()
    finally:
        session.close()
    session = Session(resume_a)
    try:
        session.wait_for(b"NORMAL")
        session.send(f"i!\x1b[27u:w\r:e {resume_b}\r".encode())
        session.wait_for(b"last")
        session.send(b"i?\x1b[27u:wq\r")
        session.finish()
        assert resume_a.read_bytes() == "start\r\na👩‍💻!z\r\nend".encode()
        assert resume_b.read_bytes() == b"start\nmid\nl?ast"
    finally:
        session.close()

    # Explicit reload can discard dirty text even when disk bytes never changed.
    reload_path = path.parent / "reload.txt"
    reload_path.write_bytes(b"original\r\n")
    session = Session(reload_path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"x:e\r")
        session.wait_for(b"Unsaved")
        before = len(session.output)
        session.send(b":e!\r")
        session.wait_for(b"original", since=before)
        session.send(b"A!\x1b[27u:wq\r")
        session.finish()
        assert reload_path.read_bytes() == b"original!\r\n"
    finally:
        session.close()

    # Usage counts survive exit without a save and are visible after restart.
    usage_dir = path.parent / "usage-fixture"
    usage_dir.mkdir()
    usage_file = usage_dir / "sample.txt"
    usage_file.write_text("one\ntwo\nthree\n")
    session = Session(usage_file)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"jjk:quit\r")
        session.finish()
    finally:
        session.close()
    counts_file = usage_dir / "state" / "den" / "usage" / "counts.json"
    assert json.loads(counts_file.read_text())["counts"] == {
        "Normal j": 2, "Normal k": 1, "Normal :": 1, "Prompt <Enter>": 1, ":quit": 1,
    }
    session = Session(usage_file)
    try:
        session.wait_for(b"NORMAL")
        session.send(b":usage\r")
        session.wait_for(b"Never used")
        after_header = len(session.output)
        session.send(b"u")
        session.wait_for(b"Used", after_header)
        session.send(b"\x1b[27u:q\r")
        session.finish()
    finally:
        session.close()
    counts = json.loads(counts_file.read_text())["counts"]
    assert counts["Normal j"] == 2 and counts[":quit"] == counts[":q"] == 1

    # Surround with closing delimiters uses the same edits through the terminal.
    surround_path = path.parent / "surround.txt"
    surround_path.write_bytes(b"outer ( one )\r\n{two}\r\n{three}\r\n")
    session = Session(surround_path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"f(ds)j0cs}]j.gg0ys$)j0.:wq\r")
        session.finish()
        assert surround_path.read_bytes() == b"(outer  one )\r\n([two])\r\n[three]\r\n"
    finally:
        session.close()

    # The first successful hx shows an X tip without intercepting the next command.
    coaching_path = path.parent / "coaching.txt"
    coaching_path.write_bytes(b"abcd\n")
    session = Session(coaching_path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"2lhx")
        session.wait_for(b"Tip:")
        session.send(b":wq\r")
        session.finish()
        assert coaching_path.read_bytes() == b"acd\n"
    finally:
        session.close()

    # Ctrl-v enters rectangular Visual mode through both terminal encodings.
    for index, ctrl_v in enumerate((b"\x16", b"\x1b[118;5u")):
        rectangle = Path(directory) / f"rectangle-{index}.txt"
        rectangle.write_bytes(b"abcd\r\nefgh\r\nijkl\r\n")
        session = Session(rectangle)
        try:
            session.wait_for(b"NORMAL")
            session.send(b"l" + ctrl_v)
            # The terminal diff can omit unchanged letters in the mode label.
            session.wait_for(b"BLOCK")
            session.send(b"2jlI>\x1b[27u:wq\r")
            session.finish()
            assert rectangle.read_bytes() == b"a>bcd\r\ne>fgh\r\ni>jkl\r\n"
        finally:
            session.close()

    # Bundled syntax arrives asynchronously and refreshes after editing.
    syntax_dir = path.parent / "syntax"
    config = syntax_dir / "config" / "den"
    config.mkdir(parents=True)
    (config / "theme.json").write_text('{"syntax":{"keyword":"#112233","comment":"#445566"}}')
    source = syntax_dir / "example.rs"
    source.write_text("fn main() {}\n")
    session = Session(source)
    try:
        session.wait_for(b"38;2;17;34;51")  # The custom keyword foreground.
        before = len(session.output)
        session.send(b"i// \x1b[27u")
        session.wait_for(b"38;2;68;85;102", since=before)  # Now the line is a comment.
        session.send(b"Q")
        session.wait_for(b"Discard")
        assert session.child.poll() is None
        session.send(b"d")
        session.finish()
        assert source.read_text() == "fn main() {}\n"
    finally:
        session.close()

    # Cross-file jumps survive a no-save exit; Ctrl-i is distinct from Tab in CSI-u.
    jump_dir = path.parent / "jump-fixture"
    jump_dir.mkdir()
    origin = jump_dir / "origin.txt"
    target = jump_dir / "target.txt"
    origin.write_text("AAAAAAAAAAAA\n")
    target.write_text("BBBBBBBBBBBB\n")
    session = Session(origin)
    try:
        session.wait_for(b"AAAAAAAAAAAA")
        session.send(f":e {target}\r".encode())
        session.wait_for(b"BBBBBBBBBBBB")
        session.send(b":q\r")
        session.finish()
    finally:
        session.close()
    session = Session(target)
    try:
        session.wait_for(b"BBBBBBBBBBBB")
        session.send(b"\x1b[111;5u")  # Ctrl-o.
        session.wait_for(b"AAAAAAAAAAAA")
        before = len(session.output)
        session.send(b"\x1b[105;5u")  # Ctrl-i.
        session.wait_for(b"BBBBBBBBBBBB", since=before)
        session.send(b":q\r")
        session.finish()
    finally:
        session.close()

    # Cursor shape follows the focused document, prompt, or picker input.
    session = Session(path)
    try:
        block, bar, underline = b"\x1b[2 q", b"\x1b[6 q", b"\x1b[4 q"
        esc = b"\x1b[27u"
        session.wait_for(block)
        for keys, style in [
            (b"i", bar), (esc, block), (b"r", underline), (b"x", block),
            (b"d", underline), (esc, block), (b":", bar), (esc, block),
            (b"r", underline), (esc, block), (esc + b"s ", bar),
            (esc, block), (b"i", bar), (b"\x03", block),
        ]:
            before = len(session.output)
            session.send(keys)
            session.wait_for(style, since=before)
        session.send(b"ZQ")
        session.finish()
    finally:
        session.close()

    # Insert-mode word deletion and line-edge keys use real control-key events.
    path = Path(directory) / "word-deletion.txt"
    path.write_bytes(b"  alpha draft  \r\nnext\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"A\x17beta\x01<\x05>\x1b[27u:q draft\x17\x01w\x05junk\x1b[27ubdw\r")
        session.finish()
        assert path.read_bytes() == b"<  alpha beta>\r\nnext\r\n", path.read_bytes()
    finally:
        session.close()

    # Counted operators, change insertion, and dot use the same semantic route
    # through real terminal events, including grouped undo and redo.
    path = Path(directory) / "operators.txt"
    path.write_bytes(b"one two three\r\nfour five\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"2dwcwnew\x1b[27u")
        session.send(b"j0.")
        session.send(b"u")
        session.send(b"\x12")
        session.send(b":wq\r")
        session.finish()
        assert path.read_bytes() == b"new\r\nnew five\r\n", path.read_bytes()
    finally:
        session.close()

    # A PCRE2 search finishes on the worker; repeat navigates the cached hits.
    path = Path(directory) / "search.txt"
    path.write_bytes(b"car 1\r\ncar 2\r\ncar 3\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"/")
        session.wait_for(b"SEARCH")
        session.send(b"\x14\x14\\d\r")
        session.wait_for(b"1/3")
        session.send(b"nrX:wq\r")
        session.finish()
        assert path.read_bytes() == b"car 1\r\ncar X\r\ncar 3\r\n", path.read_bytes()
    finally:
        session.close()

    # Project search is literal, previews context, and opens at the matching column.
    grep_repo = Path(directory) / "grep"
    grep_repo.mkdir()
    subprocess.run(["git", "init", "-q", str(grep_repo)], check=True)
    origin = grep_repo / "origin.txt"
    hit = grep_repo / "match.txt"
    origin.write_text("origin\n")
    hit.write_text("preview_before\n  a.b bar\npreview_after\n")
    session = Session(origin)
    try:
        session.wait_for(b"NORMAL")
        fcntl.ioctl(session.master, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
        os.kill(session.child.pid, signal.SIGWINCH)
        session.send(b"s/a.b\r")
        session.wait_for(b"preview_before")
        session.output = b""
        session.send(b"bar")
        session.wait_for(b"match.txt:2:3")
        landed = len(session.output)
        session.send(b"\r")
        session.wait_for(b" NORMAL  match.txt", since=landed)
        session.send(b"rX:wq\r")
        session.finish()
        assert hit.read_text() == "preview_before\n  X.b bar\npreview_after\n"
    finally:
        session.close()

    # Live grep resolves without Enter, and Enter then opens the selected result.
    session = Session(origin)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"sl")
        session.wait_for(b"Type a ripgrep pattern")
        session.send(b"X[.]b bar$")
        session.wait_for(b"match.txt:2")
        session.output = b""
        session.send(b"\x15[")  # Ctrl-u clears the old pattern.
        # Unchanged spaces can be encoded as cursor moves by the terminal diff.
        session.wait_for(b"directory)")
        session.output = b""
        session.send(b"\x15X[.]b bar$")
        session.wait_for(b"match.txt:2")
        landed = len(session.output)
        session.send(b"\r")
        # The selected row is visible before the open handoff has drained.
        session.wait_for(b" NORMAL  match.txt", since=landed)
        session.send(b"rY:wq\r")
        session.finish()
        assert hit.read_text() == "preview_before\n  Y.b bar\npreview_after\n"
    finally:
        session.close()

    # Open a Git candidate using regex, then switch back to the loaded document.
    repo = Path(directory) / "picker"
    repo.mkdir()
    subprocess.run(["git", "init", "-q", str(repo)], check=True)
    first = repo / "origin.txt"
    second = repo / "picked.rs"
    first.write_bytes(b"first\n")
    second.write_bytes(b"second\n")
    session = Session(first)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"sf")
        session.wait_for(b"Git Files")
        session.send(b"\x14^picked\\.rs$")
        session.wait_for(b"Regex")
        session.wait_for(b"picked.rs")
        session.output = b""
        session.send(b"\r")
        session.wait_for(b"second")
        session.send(b"s ")
        session.wait_for(b"Buffers")
        session.output = b""
        session.send(b"origin.txt")
        session.wait_for(b"origin.txt")
        session.output = b""
        session.send(b"\r")
        session.wait_for(b"first")
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()

    # Open a second file in a right split, edit both, and save/close each pane.
    path = Path(directory) / "left-pane.txt"
    path.write_bytes(b"left\r\n")
    right_path = Path(directory) / "right-pane.txt"
    right_path.write_bytes(b"rIGHT_PAYLOAD\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(f":vs {right_path}\r".encode())
        session.wait_for(b"rIGHT_PAYLOAD")
        session.send(b"rR\x17hrL:wq\r")  # Ctrl-w h returns to the original pane.
        session.wait_for(b"Written")
        assert path.read_bytes() == b"Left\r\n"
        assert session.child.poll() is None, ":wq should only close the current pane"
        session.send(b":wq\r")
        session.finish()
        assert right_path.read_bytes() == b"RIGHT_PAYLOAD\r\n"
    finally:
        session.close()

    # Named linewise registers, counted put/undo, and black-hole delete/repeat.
    path = Path(directory) / "registers.txt"
    path.write_bytes(b"one\r\ntwo\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b'"ayyj"a2p')
        session.send(b'u"ap')
        session.send(b'gg"_dd.')
        session.send(b'"aP:wq\r')
        session.finish()
        assert path.read_bytes() == b"one\r\none\r\n", path.read_bytes()
    finally:
        session.close()

    # Visual character change/repeat, line yank, and line delete/repeat.
    path = Path(directory) / "visual.txt"
    path.write_bytes(b"abc def\r\nghi jkl\r\nlast\r\n")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b'v2l')
        session.wait_for(b"VISU")
        session.send(b'cX\x1b[27u')
        session.send(b'j0.Vj"ay')
        session.send(b'ggVd.')
        session.send(b'"aP:wq\r')
        session.finish()
        assert path.read_bytes() == b"X jkl\r\nlast\r\nlast\r\n", path.read_bytes()
    finally:
        session.close()

    # Record/play a semantic macro, make a rectangular edit, then fork history.
    branch_file = Path(directory) / "branches.txt"
    branch_file.write_bytes(b"aba\ncdc\n")
    session = Session(branch_file)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"qaciWXX\x1b[27ujq@a")
        session.send(b"gg\x16j")  # Ctrl-v: rectangular selection.
        session.wait_for(b"BLOCK")
        session.send(b"cZ\x1b[27uuggrY:wq\r")
        session.finish()
        assert branch_file.read_bytes() == b"YX\nXX\n", branch_file.read_bytes()
    finally:
        session.close()
    session = Session(branch_file)
    try:
        session.wait_for(b"NORMAL")
        session.send(b":history\r")
        session.wait_for(b"HISTORY")
        session.send(b"k\r:wq\r")
        session.finish()
        assert branch_file.read_bytes() == b"ZX\nZX\n", branch_file.read_bytes()
    finally:
        session.close()

    # Check OSC 5522 packets without an outer terminal or a system clipboard.
    helper_dir = Path(directory) / "bin"
    helper_dir.mkdir()
    helper = helper_dir / ("pbpaste" if sys.platform == "darwin" else "wl-paste")
    helper.write_text("#!/bin/sh\nprintf '!'\n")
    helper.chmod(0o700)
    path = Path(directory) / "clipboard with spaces.txt"
    payload = "café 👩‍💻".encode()
    path.write_bytes(b"cat\n" + payload + b"\n")
    def osc5522(text):
        encoded = base64.b64encode(text)
        mime = base64.b64encode(b"text/plain")
        return (
            b"\x1b]5522;type=write\x1b\\"
            + b"".join(b"\x1b]5522;type=wdata:mime=" + mime + b";"
                       + encoded[i:i + 4096] + b"\x1b\\"
                       for i in range(0, len(encoded), 4096))
            + b"\x1b]5522;type=wdata\x1b\\"
        )

    session = Session(path, {"PATH": str(helper_dir), "WAYLAND_DISPLAY": "test"})
    try:
        session.wait_for(b"NORMAL")
        session.send(b"yiw0l y$")
        session.wait_for(osc5522(b"at"))
        at = len(session.output)
        session.send(b"0 yf")
        session.wait_for(b"\x1b[4 q", since=at)  # Waiting for the find character.
        assert b"\x1b]5522;" not in session.output[at:]
        session.send(b"a")
        session.wait_for(osc5522(b"ca"), since=at)
        at = len(session.output)
        session.send(b":copypath\r")
        session.wait_for(osc5522(str(path.resolve()).encode()), since=at)
        # Termina discards an unrecognized OSC reply, not its following keys.
        session.send(b"\x1b]5522;type=write:status=DO")
        session.send(b"NE\x1b\\j0v5l y")
        session.wait_for(osc5522(payload))
        at = len(session.output)
        session.send(b'"+yy')
        session.wait_for(osc5522(payload + b"\n"), since=at)
        session.send(b"\x1b]5522;type=write:status=EPERM\x1b\\:copy\r")
        session.wait_for(osc5522(b"cat"))
        assert b"\x1b]52;" not in session.output
        assert b"Yanked" not in session.output and b"Copied" not in session.output
        session.send(b'"+p')
        session.wait_for(b"Terminal clipboard reads are unavailable")
        session.send(b"$:paste\r")
        session.wait_for(b"Pasted")
        session.send(b":wq\r")
        session.finish()
        assert path.read_bytes() == b"cat\n" + payload + b"!\n"
    finally:
        session.close()

    repo = Path(directory) / "copylink-repo"
    repo.mkdir()
    path = repo / "link target.txt"
    path.write_bytes(b"first\nsecond\nthird\n")
    for args in (
        ["init", "-q"],
        ["add", "--", path.name],
        ["-c", "user.name=Den Test", "-c", "user.email=den@example.invalid",
         "commit", "-qm", "link fixture"],
        ["remote", "add", "fork", "https://github.com/example/project.git"],
        ["update-ref", "refs/remotes/fork/review", "HEAD"],
        ["branch", "--set-upstream-to=fork/review"],
    ):
        subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)
    link = b"https://github.com/example/project/blob/review/link%20target.txt"
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"j:copylink\r")
        session.wait_for(osc5522(link))
        at = len(session.output)
        session.send(b"Vj:")
        session.wait_for(b"'<,'>", since=at)
        session.send(b"copylink\r")
        session.wait_for(osc5522(link + b"#L2-L3"))
        at = len(session.output)
        session.send(b"\x1b[27uggccedited\x1b[27uV:copylink\r")
        session.wait_for(b"selected lines do not match upstream", since=at)
        assert b"\x1b]5522;" not in session.output[at:]
        session.send(b"\x1b[27u:qa!\r")
        session.finish()
        assert path.read_bytes() == b"first\nsecond\nthird\n"
    finally:
        session.close()

    path = Path(directory) / "large-copy.txt"
    # Split a UTF-8 scalar across packets and verify the exact size boundary.
    boundary = b"x" * 3071 + "é".encode()
    maximum = boundary.ljust(64 * 1024 - 1, b"x") + b"\n"
    original = maximum + b"x" * len(maximum) + b"\n"
    path.write_bytes(original)
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b" yy")
        session.wait_for(osc5522(maximum))
        at = len(session.output)
        session.send(b'j"+dd')
        session.wait_for(b"Clipboard copy exceeds 64 KiB", since=at)
        exported = Path(directory) / "export.txt"
        session.send(b":copyfile " + os.fsencode(exported) + b"\r")
        session.wait_until(lambda: exported.exists() and exported.stat().st_size == len(original) - len(maximum),
                           "oversized clipboard export written")
        assert exported.read_bytes() == original[len(maximum):]
        assert b"\x1b]5522;" not in session.output[at:]
        assert b"\x1b]52;" not in session.output
        session.send(b":q\r")
        session.finish()
        assert path.read_bytes() == original
    finally:
        session.close()

    # Standalone j/k count display rows; dj still deletes logical lines.
    path = Path(directory) / "display-rows.md"
    first = b"a" * 22 + b"CONTINUATION\n"
    path.write_bytes(first + b"NEXT\nKEPT\n")
    session = Session(path, columns=24)
    try:
        session.wait_for(b"1:1")
        session.send(b"gjj")
        session.wait_for(b"1:23")
        at = len(session.output)
        session.send(b"gk2j")
        session.wait_for(b"3:1", since=at)
        at = len(session.output)
        session.send(b"2k")
        session.wait_for(b"1:23", since=at)
        session.send(b"gg0vjy3G0Pggdj:wq\r")
        session.finish()
        assert path.read_bytes() == b"a" * 22 + b"CKEPT\n"
    finally:
        session.close()

    # A real bracketed paste is inserted literally, and :q cannot discard it.
    path = Path(directory) / "paste.txt"
    path.write_bytes(b"safe")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.send(b"i\x1b[200~first\n:q!\x1b[201~")
        session.send(b"\x1b[27u")
        session.send(b":q\r")
        session.wait_for(b"Unsaved")
        session.wait_for(b"Discard")
        assert session.child.poll() is None
        session.send(b"s")
        session.finish()
        assert path.read_bytes() == b"first\n:q!safe"
    finally:
        session.close()

    # Background polling reloads a clean document, but preserves dirty edits.
    path = Path(directory) / "external.txt"
    path.write_bytes(b"before")
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        replacement = Path(directory) / "replacement.txt"
        replacement.write_bytes(b"external reload")
        replacement.replace(path)
        session.wait_for(b"Reloaded")
        session.send(b"ilocal \x1b[27u")
        path.write_bytes(b"other writer")
        session.wait_for(b"save will be refused")
        session.send(b":wq\r")
        session.wait_for(b"failed:")
        assert session.child.poll() is None
        assert path.read_bytes() == b"other writer"
        session.send(b":q!\r")
        session.finish()
    finally:
        session.close()

    # SIGTERM takes the same cleanup path as ordinary quit.
    session = Session(path)
    try:
        session.wait_for(b"NORMAL")
        session.child.send_signal(signal.SIGTERM)
        session.finish()
    finally:
        session.close()

    # A failed save must not quit or destroy the in-memory text.
    session = Session(Path(directory) / "missing" / "file.txt")
    try:
        session.wait_for(b"NORMAL")
        session.send(b"ix\x1b[27u")
        session.send(b":wq\r")
        session.wait_for(b"failed:")
        assert session.child.poll() is None
        session.send(b":q!\r")
        session.finish()
    finally:
        session.close()

# Command completion and history copy only edit the draft; Enter submits it.
with tempfile.TemporaryDirectory(prefix="den-command-prompt-") as directory:
    path = Path(directory) / "example.txt"
    path.write_text("original\n")
    session = Session(path, binary=sys.argv[1])
    try:
        session.wait_for(b"original")
        session.send(b"iFIRST_\x1b[27u:wri")
        session.wait_for(b":write")
        session.send(b"\x1b[9u")
        assert path.read_text() == "original\n", "Tab ran the built-in completion"
        session.send(b"\r")
        session.wait_until(lambda: path.read_text() == "FIRST_original\n", "completed :write")
        session.send(b"0iSECOND_\x1b[27u:noh\r:")
        session.wait_for(b"Enter runs input")
        session.send(b"\x1b[A\x1b[27u\r")  # Up previews :write; Esc restores the empty draft.
        assert path.read_text() == "FIRST_original\n", "Escape lost the draft"
        session.send(b":wri\x1b[B\r")  # Enter runs the explicitly previewed history match.
        session.wait_until(lambda: path.read_text() == "SECOND_FIRST_original\n", "recalled :write")
        session.send(b":not-a-command\r\x03:cancelled-draft\x03")
        quit_after_save(session, b":q\r")
    finally:
        session.close()

    saved = path.parent / "state" / "den" / "prompt" / "commands"
    assert saved.read_text().splitlines() == ["q", "write", "noh"]
    session = Session(path, binary=sys.argv[1])
    try:
        session.wait_for(b"SECOND_FIRST_original")
        session.send(b"0iRESTART_\x1b[27u:rite\x1b[B\x1b[9u")  # Substring match, not a built-in completion.
        assert path.read_text() == "SECOND_FIRST_original\n", "Tab ran the restored command"
        session.send(b"\r")
        session.wait_until(lambda: path.read_text() == "RESTART_SECOND_FIRST_original\n",
                           "command history restored after restart")
        quit_after_save(session, b":q\r")
    finally:
        session.close()

# The fake stdin formatter lets us edit while a response is deliberately held.
with tempfile.TemporaryDirectory(prefix="den-format-") as directory:
    root = Path(directory).resolve()
    path = root / "sample.rs"
    original = b"fn main(){let n=7;}\r\n"
    path.write_bytes(original)
    formatter = root / "rustfmt"
    formatter.write_text("#!/bin/sh\n" + """set -eu
    test "$*" = '--emit stdout --edition 2021'
    input=$(cat)
    printf '%s' "$input" > input
    if [ ! -f release ]; then
        touch held
        while [ ! -f release ]; do sleep 0.01; done
    fi
    printf '// formatted result\\nfn main() {}\\n'
    """)
    formatter.chmod(0o700)
    session = Session(path, binary=sys.argv[1], columns=108,
                      extra_env={"PATH": f"{root}{os.pathsep}{os.environ['PATH']}"})
    try:
        session.wait_for(b"NORMAL")
        session.send(b"gq")
        session.wait_until(lambda: (root / "held").exists(), "formatter has snapshot")
        session.send(b"f7r8")
        (root / "release").touch()
        session.wait_for(b"Formatting canceled")
        assert b"formatted result" not in session.output
        session.send(b"gq")
        session.wait_for(b"formatted result")
        assert b"n=8" in (root / "input").read_bytes()
        assert path.read_bytes() == original
        session.send(b"u:wq\r")
        session.finish()
        assert path.read_bytes() == original.replace(b"7", b"8")
    finally:
        (root / "release").touch()
        session.close()

with tempfile.TemporaryDirectory(prefix="den-resume-") as directory:
    root = Path(directory).resolve()
    a = root / "alpha-project"
    b = root / "group" / "beta-project"
    for repo in (a, b):
        repo.mkdir(parents=True)
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
    pinned = a / "pinned.txt"
    recent = a / "recent.txt"
    target = b / "target.txt"
    pinned.write_text("9999999999999999\n")
    recent.write_text("5555555555555555\n")
    target.write_text("2222222222222222\n")
    env = {"XDG_STATE_HOME": str(root / "state"), "DEN_PROJECT_DIRS": str(root)}
    session = Session(pinned, extra_env=env, columns=110)
    try:
        session.wait_for(b"9999999999999999")
        session.send(b"mm")
        session.wait_for(b"Bookmarked in slot 1")
        session.send(f":e {recent}\r".encode())
        session.wait_for(b"5555555555555555")
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()

    session = Session(recent, extra_env=env, columns=110)
    try:
        session.wait_for(b"5555555555555555")
        session.send(b"so")
        session.wait_for(b" Recent ")
        session.wait_for(b"pinned.txt")
        session.send(b"\x03ma")  # Close the picker and use the persisted slot.
        session.wait_for(b"9999999999999999")
        session.send(b"sp")
        session.wait_for(b"Projects")
        session.output = b""
        session.send(b"beta-project")
        session.wait_for(b"beta-project")
        session.send(b"\r")
        session.wait_for(b"target.txt")
        session.send(b"\r")
        session.wait_for(b"2222222222222222")
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()

with tempfile.TemporaryDirectory(prefix="den-last-file-") as directory:
    root = Path(directory).resolve()
    earlier = root / "previous.txt"
    latest = root / "latest file.txt"
    earlier.write_text("EARLIER FILE\n")
    latest.write_text("FIRST ROW\nSECOND ROW\nLAST FILE MARKER\n")
    env = {"XDG_STATE_HOME": str(root / "state"), "XDG_CONFIG_HOME": str(root / "config")}

    def open_and_exit(path, marker, keys=b""):
        session = Session(path, extra_env=env, columns=110)
        try:
            session.wait_for(marker)
            session.send(keys + b":qa\r")
            session.finish()
            return session.output
        finally:
            session.close()

    flag = Path("--last-file")
    open_and_exit(flag, b"[No Name]")  # No previous visits.
    open_and_exit(earlier, b"EARLIER FILE")
    open_and_exit(latest, b"LAST FILE MARKER", b"3G04l")
    opened = open_and_exit(flag, b"LAST FILE MARKER")
    assert b" 3:5" in opened, "--last-file should restore the remembered caret"
    latest.unlink()
    open_and_exit(flag, b"EARLIER FILE")
    assert not latest.exists()
    earlier.unlink()
    open_and_exit(flag, b"[No Name]")

    binary = Path(Session.keywords["binary"]).resolve()
    conflict = subprocess.run([binary, "--last-file", earlier], capture_output=True, timeout=5)
    assert conflict.returncode != 0 and b"--last-file cannot be combined" in conflict.stderr

with tempfile.TemporaryDirectory(prefix="den-restore-") as directory:
    root = Path(directory).resolve()
    first, second = root / "one.txt", root / "two.txt"
    first.write_text("FIRST_WORKSPACE_FILE\n")
    second.write_text("SECOND_WORKSPACE_FILE\n")
    session = Session(root / "--restore", argument="--restore", cwd=root, columns=100)
    try:
        session.wait_for(b"[No Name]")
        session.send(b":e one.txt\r")
        session.wait_for(b"FIRST_WORKSPACE_FILE")
        session.send(b":vs two.txt\r")
        session.wait_for(b"SECOND_WORKSPACE_FILE")
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()
    session = Session(root / "--restore", argument="--restore", cwd=root, columns=100)
    try:
        session.wait_for(b"FIRST_WORKSPACE_FILE")
        session.wait_for(b"SECOND_WORKSPACE_FILE")
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()
    binary = Path(Session.keywords["binary"]).resolve()
    conflict = subprocess.run([binary, "--restore", "--agent"], capture_output=True, timeout=5)
    assert conflict.returncode != 0 and b"--restore cannot be combined" in conflict.stderr

with tempfile.TemporaryDirectory(prefix="den-buffer-row-") as directory:
    root = Path(directory)
    first, second = root / "one.txt", root / "two.txt"
    first.write_text("1111111111111111\n")
    second.write_text("2222222222222222\n")
    session = Session(first, columns=90)
    try:
        session.wait_for(b"1111111111111111")
        session.send(f":e {second}\r".encode())
        session.wait_for(b"2222222222222222")
        for keys, marker in [(b"]b", b"1111111111111111"),
                             (b"\x1e", b"2222222222222222"),  # Legacy Ctrl-6 / Ctrl-^.
                             (b"\x1b[54;5u", b"1111111111111111"),  # CSI-u Ctrl-6.
                             (b"[b", b"2222222222222222")]:
            before = len(session.output)
            session.send(keys)
            session.wait_for(marker, since=before)
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()


with tempfile.TemporaryDirectory(prefix="den-tabs-") as directory:
    first = Path(directory) / "home.txt"
    second = Path(directory) / "work.txt"
    first.write_text("1111111111111111\n")
    second.write_text("2222222222222222\n")
    session = Session(first, columns=90)
    try:
        session.wait_for(b"1111111111111111")
        session.send(f":tabnew {second}\r".encode())
        session.wait_for(b"2222222222222222")
        for keys, marker in [(b"gT", b"1111111111111111"), (b"2gt", b"2222222222222222")]:
            before = len(session.output)
            session.send(keys)
            session.wait_for(marker, since=before)
        closing = len(session.output)
        session.send(b"i!\x1b[27u:tabclose\r")
        session.wait_for(b"Close tab:", since=closing)
        # The confirmation title draws before Save/Discard can take input.
        session.wait_for(b"Discard", since=closing)
        before = len(session.output)
        session.send(b"s")
        session.wait_for(b"1111111111111111", since=before)
        assert second.read_text() == "!2222222222222222\n"
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()


with tempfile.TemporaryDirectory(prefix="den-explorer-follow-") as directory:
    root = Path(directory)
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    anchor = root / "anchor.txt"
    anchor.write_text("EXPLORER FOLLOW START\n")
    nested = root / "src" / "checkout"
    nested.mkdir(parents=True)
    (nested / "price.txt").write_text("FOCUSED FILE CONTENT\n")
    (nested / "sibling.txt").write_text("only visible when checkout expands\n")
    session = Session(anchor, columns=100, rows=20)
    try:
        session.wait_for(b"EXPLORER FOLLOW START")
        session.send(b" e")
        session.wait_for(b"Explorer:")
        assert b"sibling.txt" not in session.output
        session.send(f"\x17l:e {nested / 'price.txt'}\r".encode())
        session.wait_for(b"FOCUSED FILE CONTENT")
        session.wait_for(b"sibling.txt")
        session.send(b"i!\x1b[27u:w\r")
        session.wait_until(lambda: (nested / "price.txt").read_text() == "!FOCUSED FILE CONTENT\n", "write in still-focused file window")
        quit_after_save(session)
    finally:
        session.close()


if sys.platform == "linux" and shutil.which("gio"):
    with tempfile.TemporaryDirectory(prefix="den-explorer-trash-") as directory:
        root = Path(directory)
        project = root / "project"
        project.mkdir()
        subprocess.run(["git", "init", "-q", str(project)], check=True)
        anchor, removed = project / "anchor.txt", project / "victim.txt"
        anchor.write_text("ANCHOR DOCUMENT\n")
        removed.write_text("recoverable explorer fixture\n")
        home, data = root / "home", root / "data"
        home.mkdir()
        data.mkdir()
        session = Session(anchor, {"HOME": str(home), "XDG_DATA_HOME": str(data),
                                   "GIO_USE_VFS": "local"}, columns=100, rows=20)
        try:
            session.wait_for(b"ANCHOR DOCUMENT")
            session.send(b" e")
            session.wait_for(b"victim.txt")
            session.send(b"jdd:w\r\r")
            session.wait_for(b"filesystem changes")
            assert removed.is_file(), "an Enter in the opening burst must not approve Trash"
            session.send(b"\r")
            session.wait_until(lambda: not removed.exists(), "confirmed move to Trash")
            assert (data / "Trash/files/victim.txt").read_text() == "recoverable explorer fixture\n"
            assert str(removed) in (data / "Trash/info/victim.txt.trashinfo").read_text()
            session.wait_for(b"1 explorer changes")
            session.send(b":qa\r")
            session.finish()
        finally:
            session.close()


if sys.platform == "linux":
    with tempfile.TemporaryDirectory(prefix="den-explorer-partial-") as directory:
        root = Path(directory)
        project, tools = root / "project", root / "bin"
        project.mkdir()
        subprocess.run(["git", "init", "-q", str(project)], check=True)
        tools.mkdir()
        gio = tools / "gio"
        gio.write_text('#!/bin/sh\nif [ "$1" = help ]; then exit 0; fi\necho "fixture: Trash unavailable" >&2\nexit 1\n')
        gio.chmod(0o755)
        anchor, victim = project / "anchor.txt", project / "victim.txt"
        anchor.write_text("ANCHOR DOCUMENT\n")
        victim.write_text("must remain in place\n")
        session = Session(anchor, {"PATH": f"{tools}:{os.environ.get('PATH', '')}"}, columns=100, rows=20)
        try:
            session.wait_for(b"ANCHOR DOCUMENT")
            session.send(b" E")
            session.wait_for(b"victim.txt")
            session.send(b"cwaltered\x1b[27ujdd:w\r")
            session.wait_for(b"filesystem changes")
            session.send(b"\r")
            session.wait_for(b"Not confirmed: Trash")
            assert not anchor.exists() and (project / "altered.txt").is_file()
            assert victim.read_text() == "must remain in place\n"
            session.send(b"\x1b[27u:w\r")
            session.wait_for(b"1 filesystem changes")
            before_cancel = len(session.output)
            session.send(b"\x1b[27u")
            # The review hides the cursor; wait for its return in the Explorer.
            session.wait_for(b"\x1b[?25h", since=before_cancel)
            session.send(b":qa!\r")
            session.finish()
            assert not anchor.exists()
            assert (project / "altered.txt").read_text() == "ANCHOR DOCUMENT\n"
            assert victim.read_text() == "must remain in place\n"
        finally:
            session.close()


with tempfile.TemporaryDirectory(prefix="den-git-diff-") as directory:
    root = Path(directory)
    project = root / "project"
    project.mkdir()
    subprocess.run(["git", "init", "-q", str(project)], check=True)
    source = project / "a.txt"
    source.write_text("STAGED SOURCE\n")
    subprocess.run(["git", "-C", str(project), "add", "a.txt"], check=True)
    (project / "b.txt").write_text("TREE PAYLOAD\n")
    index = (project / ".git/index").read_bytes()
    session = Session(source, {"XDG_STATE_HOME": str(root / "state"),
                               "XDG_CONFIG_HOME": str(root / "config")}, columns=108, rows=22)
    try:
        session.wait_for(b"STAGED SOURCE")
        session.send(b"iUNSAVED_\x1b[27u:gitdiff --here --unified --no-tree\r")
        session.wait_for("Index → Live buffer".encode())
        session.send(b" edd:w\r", drain=False)
        session.wait_for(b"CHANGES")
        assert source.read_text() == "STAGED SOURCE\n"
        offset = len(session.output)
        session.send(b"\x1b[108;5uj e/UNSAVED_\r")
        # The terminal may reuse unchanged cells in the rest of the feedback.
        session.wait_for(b"Pattern not found", since=offset)  # Only the comparison contains UNSAVED_.
        session.send(b"\x03/b.txt\r")
        assert b"TREE PAY" not in session.output  # Search selects a row, not a file.
        session.send(b"\r\x1b[108;5ugg0dd:w\r", drain=False)
        session.wait_for(b"TREE PAY")
        assert source.read_text() == "STAGED SOURCE\n"
        assert (project / "b.txt").read_text() == "TREE PAYLOAD\n"
        session.send(b"\x1b[108;5uiEDITED_\x1b[27u:w\r")
        session.wait_until(lambda: (project / "b.txt").read_text() == "EDITED_TREE PAYLOAD\n",
                           "save through the live Git diff buffer")
        offset = len(session.output)
        session.send(b":gitdiff --here --side-by-side\r")
        session.wait_for("Live buffer · b.txt".encode(), since=offset)
        session.send(b"0iWIDE_\x1b[27u:w\r")
        session.wait_until(lambda: (project / "b.txt").read_text() == "WIDE_EDITED_TREE PAYLOAD\n",
                           "save through the side-by-side working buffer")
        quit_after_save(session, b":qa!\r")
        assert source.read_text() == "STAGED SOURCE\n"
        assert (project / ".git/index").read_bytes() == index
    finally:
        session.close()


class WebFixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/agent.ts?raw=1":
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'export const marker = "web startup fixture";\n')

    def log_message(self, *_args):
        pass


with HTTPServer(("127.0.0.1", 0), WebFixture) as server, \
        tempfile.TemporaryDirectory(prefix="den-web-startup-") as directory:
    url = f"http://127.0.0.1:{server.server_port}/agent.ts"
    env = {"NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1"}
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        session = Session(Path(directory) / "unused.txt", extra_env=env,
                          argument=f"{url}?raw=1#fragment", columns=100)
        try:
            session.wait_for(b"web startup fixture")
            session.wait_for(url.encode())
            session.wait_for(b"fetched")
            session.wait_for(b"UTC")
            assert b"raw=1" not in session.output and b"#fragment" not in session.output
            before_save = len(session.output)
            session.send(b":w\r")
            session.wait_for(b"documents are read-only", since=before_save)
            session.send(b":qa\r")
            session.finish()
        finally:
            session.close()

        binary = Path(Session.keywords["binary"]).resolve()
        failure = subprocess.run([binary, url], env={**os.environ, **env},
                                 capture_output=True, timeout=10)
        assert failure.returncode != 0 and b"HTTP 404" in failure.stderr, failure.stderr
    finally:
        server.shutdown()
        worker.join()

with tempfile.TemporaryDirectory(prefix="den-shell-config-") as directory:
    root = Path(directory)
    path = root / "example.txt"
    path.write_text("example\n")
    tools = root / "bin"
    tools.mkdir()
    home = root / "home"
    config_dir = home / ".config" / "den"
    config_dir.mkdir(parents=True)
    config = config_dir / "config.toml"
    env = {"PATH": str(tools), "HOME": str(home), "XDG_CONFIG_HOME": "relative-config"}
    for name, marker in [("fish", "FISH-SELECTED"), ("bash", "BASH-SELECTED"),
                         ("custom-shell", "CONFIG-SELECTED")]:
        shell = tools / name
        shell.write_text(f"#!/bin/sh\nprintf '{marker}\\n'\nexec /bin/sh\n")
        shell.chmod(0o700)

    def expect_shell(marker):
        with_config = Session(path, env, columns=108)
        try:
            with_config.wait_for(b"NORMAL")
            with_config.send(b":term\r")
            with_config.wait_for(marker)
            with_config.send(b"\x1c\x11")  # Ctrl-\ then Ctrl-q.
            with_config.finish()
        finally:
            with_config.close()

    expect_shell(b"FISH-SELECTED")
    (tools / "fish").chmod(0o600)
    expect_shell(b"BASH-SELECTED")
    config.write_text('shell = "custom-shell"\n')
    expect_shell(b"CONFIG-SELECTED")
    config.write_text('shell = "absent-shell"\n')
    session = Session(path, env, columns=108)
    try:
        session.wait_for(b"NORMAL")
        session.send(b":term\r")
        session.wait_for(b'Configured shell "absent-shell"')
        assert b"BASH-SELECTED" not in session.output
        session.send(b":qa\r")
        session.finish()
    finally:
        session.close()

    config.write_text('shell = 42\n')
    result = subprocess.run([str(BINARY), str(path)],
                            env={**os.environ, **env}, capture_output=True, timeout=8)
    assert result.returncode == 1 and str(config).encode() in result.stderr, result
    assert b"\x1b[?1049h" not in result.stdout

print("PTY smoke: modal editing, search, project and last-file resume, web URL startup, splits, clipboard, formatting, persistent undo and cursor positions, save, Unicode/CRLF, resize, external reload/conflict, shell config, and terminal cleanup OK")
