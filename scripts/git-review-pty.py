#!/usr/bin/env python3
# /// script
# requires-python = ">=3.10"
# dependencies = ["pyte==0.8.2"]
# ///
"""Exercise live Git exploration and staging through the real Den binary."""
import argparse
from pathlib import Path
import subprocess
import tempfile

import pyte

from pty_session import Session

COMPLETE = "Exploration complete: 100% visited"


class ReviewScreen(pyte.Screen):
    def __init__(self, columns, rows):
        super().__init__(columns, rows)
        self.frames = []

    def set_mode(self, *modes, **kwargs):
        super().set_mode(*modes, **kwargs)
        self.checkpoint(modes, kwargs)

    def reset_mode(self, *modes, **kwargs):
        super().reset_mode(*modes, **kwargs)
        self.checkpoint(modes, kwargs)

    def checkpoint(self, modes, options):
        # Ratatui has drawn the cells when it sets cursor visibility, even
        # if a visible caret hasn't moved to its final position yet.
        if options.get("private") and 25 in modes:
            self.frames.append(self.display)


def git_review(binary, root):
    repo = root / "repo"
    repo.mkdir()
    base = repo / "base.txt"
    first = repo / "10-first.txt"
    second = repo / "20-second.txt"
    unviewable = repo / "00-unviewable.bin"

    def git(*args):
        subprocess.run(["git", "-C", str(repo), *args], check=True)

    git("init", "-q")
    git("config", "core.excludesFile", "/dev/null")
    base.write_text("Unchanged baseline\n")
    git("add", "--", base.name)
    git("-c", "user.name=Den Test", "-c", "user.email=den@example.test",
        "-c", "commit.gpgsign=false", "commit", "-qm", "base")
    unviewable.write_bytes(b"not\0text\n")
    first.write_text("first-a\nfirst-b\n")

    columns, rows = 150, 26
    screen = ReviewScreen(columns, rows)
    stream = pyte.ByteStream(screen)
    env = {"XDG_STATE_HOME": str(root / "state"), "XDG_CONFIG_HOME": str(root / "config")}
    editor = Session(base, env, binary=binary, rows=rows, columns=columns,
                     cwd=repo, on_output=stream.feed)

    def send(keys):
        editor.send(keys, drain=False)

    def visible(text):
        return any(text in row for row in screen.display)

    def wait(text):
        editor.wait_until(lambda: visible(text), repr(text))

    def status(text):
        editor.wait_until(lambda: text in screen.display[-1], f"status containing {text!r}")

    try:
        status(base.name)
        send(b" xx")
        wait("New · Unstaged changes")
        send("New · Unstaged changes\r".encode())
        # The binary sorts first, but the review must open the text patch and
        # count only its two changed rows. Merely opening it earns no visits.
        status("0% · 0/1 files · Seen 0/2 changed rows")
        editor.wait_until(
            lambda: not screen.cursor.hidden
            and "first-a" in screen.display[screen.cursor.y],
            "visible caret on the first working line",
        )
        send(b"0iEDITED-")
        wait("EDITED-first-a")
        assert first.read_text() == "first-a\nfirst-b\n", "Insert wrote to disk before save"
        send(b"\x1b")
        editor.wait_until(lambda: screen.display[-1].startswith(" NORMAL "), "Normal mode")
        send(b"u")
        editor.wait_until(lambda: not visible("EDITED-first-a"), "undo in the working buffer")
        send(b":w\r")
        wait("Written")
        status("/2 changed rows")
        assert first.read_text() == "first-a\nfirst-b\n", "save after undo changed the file"
        send(b"j")
        status("100% · 1/1 files · Seen 2/2 changed rows")
        wait(COMPLETE)

        # Don't send input here: it could itself trigger a redraw or dismiss the
        # toast. Inspect the first complete frame with the decreased progress,
        # not a later frame where the toast might already have timed out.
        since = len(screen.frames)
        second.write_text("remain-a\nremain-b\n")
        reduced = "50% · 1/2 files · Seen 2/4 changed rows"

        def refreshed_frames():
            return [frame for frame in screen.frames[since:] if reduced in frame[-1]]

        editor.wait_until(refreshed_frames, "background refresh to decrease review progress")
        refreshed = refreshed_frames()[0]
        assert any("first-b" in row for row in refreshed), "refresh left the original patch"
        assert not any(COMPLETE in row for row in refreshed), "stale completion toast after refresh"

        send(b"]u")
        wait("remain-a")
        status("100% · 2/2 files · Seen 4/4 changed rows")

        git("add", "--", first.name, second.name)
        status("0% · 0/0 files · Seen 0/0 changed rows")
        send(b" xx")
        wait("Unstaged changes · Active · 0% · 0/0 files")
        wait("Staged changes · Paused · 100% · 2/2 files")
        send("New · Staged changes\r".encode())
        # The loading view can already show the new exploration's totals.
        editor.wait_until(
            lambda: visible("Index (read-only)")
            and not screen.cursor.hidden
            and "0% · 0/2 files · Seen 0/4 changed rows" in screen.display[-1],
            "staged comparison with a visible caret and 0/4 changed rows seen",
        )

        send(b":qa\r")
        editor.finish()
    finally:
        editor.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="target/debug/den")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="den-git-review-") as temp:
        git_review(args.binary, Path(temp).resolve())
    print("Git review PTY: binary skipped, dwell and idle refresh, next unseen, and staging transfer OK")


if __name__ == "__main__":
    main()
