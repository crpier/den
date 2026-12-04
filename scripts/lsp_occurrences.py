"""Binding-identity fixture shared by scripted and real rust-analyzer PTY tests."""
import os
from pathlib import Path
import re
from shlex import quote
import sys
from tempfile import TemporaryDirectory

from pty_session import Session


SOURCE = '''struct Item { value: i32 }
struct Other { value: i32 }
fn demo(value: i32) {
    let nested = || value + value;
    let value = value + 1;
    let item = Item { value };
    let other = Other { value: 0 };
    let _ = item.value + other.value + value;
    let Item { value } = item;
    let _ = value;
    let _ = "😀value"; // value
    let _ = /*😀*/ 0;
}
fn main() { demo(1); }
'''
# Row and display column, both one-based. Shorthand is intentionally not a stop.
RINGS = (
    ((3, 9), (4, 21), (4, 29), (5, 17)),
    ((5, 9), (8, 40)),
    ((1, 15), (8, 18)),
    ((2, 16), (7, 25), (8, 32)),
    ((10, 13), (12, 20)),
)


def run(binary, *, scripted=False):
    with TemporaryDirectory(prefix="den-occurrences-") as directory:
        root = Path(directory).resolve()
        (root / "Cargo.toml").write_text('[package]\nname="den_occurrences"\nversion="0.1.0"\nedition="2021"\n')
        main = root / "src/main.rs"
        main.parent.mkdir()
        original = SOURCE.replace("\n", "\r\n").encode()
        main.write_bytes(original)
        env = None
        if scripted:
            analyzer = root / "rust-analyzer"
            peer = Path(__file__).with_name("fake-rust-analyzer.py").resolve()
            stderr = root / "analyzer.stderr"
            analyzer.write_text(f"#!/bin/sh\nexec {quote(sys.executable)} {quote(str(peer))} 2>{quote(str(stderr))}\n")
            analyzer.chmod(0o700)
            env = {"PATH": f"{root}{os.pathsep}{os.environ['PATH']}"}
        session = Session(main, binary=binary, columns=110, rows=24, extra_env=env)
        try:
            def at(keys, point):
                row, col = point
                # Match the cursor positioning after paint, not a row repaint.
                marker = f"\x1b[?25h\x1b[{row};{col + 3}H".encode()
                before = len(session.output)
                session.send(keys)
                session.wait_for(marker, since=before)

            def goto(point):
                row, col = point
                session.send(f"{row}G0{col - 1}l".encode() if col > 1 else f"{row}G0".encode())

            session.wait_for(b"NORMAL")
            session.send(b"12G0f0clvalue\x1b[27u")  # The use after an astral character exists only in memory.
            for ring in RINGS:
                for key, direction in ((b"\x0e", 1), (b"\x10", -1)):
                    goto(ring[0])
                    for i in range(1, len(ring) + 1):
                        at(key, ring[(i * direction) % len(ring)])
                    at(b"\x0f", ring[-direction % len(ring)])
            goto(RINGS[0][0])
            at(b"2\x0e", RINGS[0][2])
            at(b"\x0f", RINGS[0][0])
            if scripted:
                races(session, root, goto, at)
            session.send(b":qa!\r")
            session.finish()
            assert main.read_bytes() == original
        except BaseException:
            if scripted and stderr.exists():
                print(stderr.read_text(), file=sys.stderr)
            raise
        finally:
            session.close()


def races(session, root, goto, at):
    start, next_use, _, previous_use = RINGS[0]

    def mark(mode):
        session.wait_until(lambda: (root / mode).exists(), mode)

    def request(mode, keys=b"\x0e"):
        (root / "occurrence-control").write_text(mode)
        session.send(keys)
        mark(mode)

    def stays(point, before):
        session.drain(0.25)
        positions = re.findall(rb"\x1b\[\?25h\x1b\[(\d+);(\d+)H", session.output[before:])
        row, col = point
        assert positions and tuple(map(int, positions[-1])) == (row, col + 3), (mode, positions)

    for mode, keys in (
        ("hold-caret", b"lh"),
        ("hold-prompt", b":\x03"),
        ("hold-edit", b"i!\x1b[27uu"),
        ("hold-split", b"\x17v\x17h\x17l:only\r"),
    ):
        goto(start)
        request(mode)
        before = len(session.output)
        session.send(keys)
        mark(f"canceled-{mode}")
        stays(start, before)

    opening = len(session.output)
    session.send(f":tabedit {root / 'src/main.rs'}\r".encode())
    session.wait_for(b"1: main.rs", since=opening)  # The guarded open has installed the tab bar.
    goto(start)
    request("hold-tab")
    session.send(b"gTgt")
    mark("canceled-hold-tab")
    session.send(b":tabclose\r")
    goto(start)

    request("hold-superseded")
    at(b"\x10", previous_use)
    mark("canceled-hold-superseded")
    at(b"\x0f", start)

    for mode, keys in (("malformed", b"\x0e"), ("unanchored", b"\x0e"), ("full-cycle", b"4\x0e")):
        goto(start)
        before = len(session.output)
        request(mode, keys)
        stays(start, before)
    # The fixture pauses idle previews during the explicit-request cases so
    # an idle request cannot race them for a scripted reply. Hover signals the
    # fixture to report readiness again without starting an occurrence jump.
    goto(start)
    (root / "occurrence-control").write_text("hold-idle")
    session.send(b"K")
    mark("hold-idle")
    session.send(b":")
    mark("canceled-hold-idle")
    session.send(b"\x03")

    # The next reply is produced by standing still, not by pressing a jump key.
    goto(start)
    (root / "occurrence-control").write_text("idle-ready")
    before = len(session.output)
    session.send(b"K")
    mark("idle-ready")
    session.wait_for(b"48;2;73;77;100mvalue", since=before)
    (root / "occurrence-control").write_text("unexpected-request")
    at(b"\x0e", next_use)
    at(b"\x10", start)
    assert (root / "occurrence-control").read_text() == "unexpected-request"
    (root / "occurrence-control").unlink()
    at(b"\x0f", next_use)
