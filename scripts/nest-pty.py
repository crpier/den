#!/usr/bin/env python3
"""Optional terminal smoke against Nest's real offline daemon; no provider credentials."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time

from pty_session import Session


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--nest", type=Path, default=Path.home() / "Projects/nest")
    parser.add_argument("--binary", type=Path, default=Path("target/debug/den"))
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="den-nest-") as temp:
        root = Path(temp)
        project = root / "project"
        project.mkdir()
        original = project / "first.txt"
        original.write_text("First file\n")
        other = project / "other.txt"
        other.write_text("Neighbor content\n")
        subprocess.run(["git", "init", "-q", str(project)], check=True)
        subprocess.run(["git", "-C", str(project), "add", "."], check=True)
        subprocess.run(["git", "-C", str(project), "-c", "user.name=Fixture", "-c",
                        "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false",
                        "commit", "-qm", "fixture"], check=True)
        state = root / "daemon"
        state.mkdir(mode=0o700)
        socket = state / "nest.sock"
        with (root / "daemon.log").open("w+") as log:
            daemon = subprocess.Popen(["node", "test/fixtures/offline-daemon.ts", str(state), "projects"],
                                      cwd=args.nest, stdout=log, stderr=log)
            try:
                for _ in range(160):
                    if socket.exists() or daemon.poll() is not None:
                        break
                    time.sleep(0.05)
                if not socket.exists():
                    log.seek(0)
                    raise AssertionError(log.read())

                def sessions():
                    body = subprocess.check_output(["curl", "-qsS", "--fail", "--noproxy", "*",
                                                    "--unix-socket", str(socket), "http://localhost/sessions"])
                    return [e["id"] for e in json.loads(body)["sessions"] if e.get("checkout")]

                editor = Session(original, {"DEN_NEST_SOCKET": str(socket)}, binary=args.binary,
                                 rows=27, columns=136)
                try:
                    def run(command, marker):
                        since = len(editor.output)
                        editor.send(command)
                        editor.wait_for(marker, since)

                    editor.wait_for(b"First file")
                    editor.send(b":tabnew\r")
                    run(f":vsplit {other}\r".encode(), b"Neighbor")
                    editor.send(b"\x1b[104;5u")  # Attach Nest in the left window.
                    run(b":nest\r", b"Nest sessions")
                    run(f":nestnew {project}\r".encode(), b"Nest #")
                    first, = sessions()
                    editor.wait_for(b"Nest prompt")
                    editor.send(b"\rparked-draft\x03")
                    run(f":nestnew {project}\r".encode(), b"Nest #")
                    second, = set(sessions()) - {first}
                    editor.send(b"\rZZZ-OTHER\x03")
                    run(f":nest {first}\r".encode(), b"parked-draft")
                    run(f":nest {second}\r".encode(), b"ZZZ-OTHER")
                    run(f":nest {first}\r".encode(), f"Nest #{first}".encode())
                    run(b"\r", b"INSERT")
                    editor.send(b"\x7f" * len("parked-draft"))
                    run(b"Record one effect.\r\r- Keep the **result**.\x13", b"accepted")
                    editor.send(b"\x03\x1b[108;5u")  # Transcript, then file pane; no focus steal on reply.
                    editor.wait_for(b"Recorded")
                    editor.send(b"iFOCUS_OK ")
                    editor.send(b"\x1b")
                    editor.send(b":w\r")
                    editor.wait_until(lambda: other.read_text().startswith("FOCUS_OK Neighbor content"),
                                      "save in the still-focused file split")
                    assert original.read_text() == "First file\n"
                    editor.send(b":qa\r")
                    editor.finish()
                    assert (project / "effects.log").read_text().splitlines() == ["recorded"]
                    view = subprocess.check_output(["curl", "-qsS", "--fail", "--noproxy", "*",
                                                    "--unix-socket", str(socket),
                                                    f"http://localhost/chats/{first}/view"])
                    messages = [m for entry in json.loads(view)["entries"] for m in entry["model"]]
                    assert [m["content"] for m in messages if m["role"] == "user"] == [
                        "Record one effect.\n\n- Keep the **result**."
                    ]
                finally:
                    editor.close()
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                    try:
                        daemon.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        daemon.kill()
                        daemon.wait()
    print("Nest PTY: list/create/attach/switch, parked drafts, send/reply, split focus and terminal restoration OK")


if __name__ == "__main__":
    main()
