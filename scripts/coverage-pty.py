#!/usr/bin/env python3
"""Exercise opt-in coverage using a two-file Git picker and Quickfix."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from pty_session import Session


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/debug/den")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="den-coverage-") as temp:
        project = Path(temp)
        first = project / "first.txt"
        second = project / "second.txt"
        first.write_text("First exploration file\n" * 40)
        second.write_text("Second exploration file\n" * 60)
        subprocess.run(["git", "init", "-q", str(project)], check=True)
        subprocess.run(["git", "-C", str(project), "add", "first.txt", "second.txt"], check=True)
        editor = Session(first, binary=args.binary, rows=34, columns=150, cwd=project)
        try:
            editor.wait_for(b"First exploration file")
            assert b"Seen " not in editor.output
            editor.send(b"sf")
            editor.wait_for(b"second.txt")
            editor.send(b"\t\t\x11")  # Mark both, then pin to Quickfix.
            editor.wait_for(b"col 1")
            editor.send(b":coverage quickfix\r")
            editor.wait_for(b"started: 2")
            editor.drain(0.50)
            since = len(editor.output)
            editor.send(b":coverage status\r")
            editor.wait_for(b"0/2 files", since=since)
            since = len(editor.output)
            editor.send(b"\r")  # Take the first pinned location out of the Quickfix window.
            editor.drain(0.10)
            editor.send(b"j")
            editor.drain(0.55)
            editor.send(b":coverage status\r")
            editor.wait_for(b"1/2 files", since=since)
            since = len(editor.output)
            editor.send(b"]q")
            editor.wait_for(b"Second exploration file", since=since)
            editor.drain(0.65)
            editor.send(b":coverage status\r")
            editor.wait_for(b"2/2", since=since)
            since = len(editor.output)
            editor.send(b":coverage\r")
            editor.wait_for(b"started: 1", since=since)
            since = len(editor.output)
            editor.send(b":coverage previous\r")
            editor.wait_for(b"2/2", since=since)
            since = len(editor.output)
            editor.send(b" xp")
            editor.wait_for(b"Exploration paused", since=since)
            editor.send(b":qa\r")
            editor.finish()
        finally:
            editor.close()
        editor = Session(first, binary=args.binary, rows=34, columns=150, cwd=project)
        try:
            editor.wait_for(b"First exploration file")
            assert b"Seen " not in editor.output
            editor.send(b" xx")
            editor.wait_for(b"Explorations")
            editor.send(b"2 selected")
            editor.wait_for(b"2/2 files")
            since = len(editor.output)
            editor.send(b"\r")
            editor.wait_for(b"2/2", since=since)
            editor.send(b":coverage stop\r:coverage status\r")
            editor.wait_for(b"No exploration in progress")
            editor.send(b":qa\r")
            editor.finish()
        finally:
            editor.close()
    print("Coverage PTY: explicit movement, Quickfix sets, pause, persistence, resume, and stop OK")


if __name__ == "__main__":
    main()
