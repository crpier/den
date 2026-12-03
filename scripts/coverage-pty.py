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
            editor.send(b"\r")
            editor.drain(0.65)
            editor.send(b":coverage status\r")
            editor.wait_for(b"1/2")
            since = len(editor.output)
            editor.send(b"]q")
            editor.wait_for(b"Second exploration file", since=since)
            editor.drain(0.65)
            editor.send(b":coverage status\r")
            editor.wait_for(b"2/2", since=since)
            editor.send(b":coverage stop\r")
            editor.send(b":coverage status\r")
            editor.wait_for(b"progress")
            editor.send(b":qa\r")
            editor.finish()
        finally:
            editor.close()
    print("Coverage PTY: Quickfix file set, idle dwell, visited-file totals, and explicit stop OK")


if __name__ == "__main__":
    main()
