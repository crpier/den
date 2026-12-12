#!/usr/bin/env python3
"""Optional terminal smoke against Nest's real offline daemon; no provider credentials."""
import argparse
from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import re
from socketserver import UnixStreamServer
import subprocess
import tempfile
from threading import Event, Thread
import time

from pty_session import Session


def exercise_queue(args, root, project, original):
    state = root / "queue-daemon"
    state.mkdir(mode=0o700)
    socket = state / "nest.sock"
    with (root / "queue-daemon.log").open("w+") as log:
        daemon = subprocess.Popen(["node", "test/fixtures/offline-daemon.ts", str(state), "round"],
                                  cwd=args.nest, stdout=log, stderr=log)
        try:
            for _ in range(160):
                if socket.exists() or daemon.poll() is not None:
                    break
                time.sleep(0.05)
            if not socket.exists():
                log.seek(0)
                raise AssertionError(log.read())
            editor = Session(original, {"DEN_NEST_SOCKET": str(socket)}, binary=args.binary,
                             rows=35, columns=136, cwd=project)
            try:
                def run(command, marker):
                    since = len(editor.output)
                    editor.send(command)
                    editor.wait_for(marker, since)

                editor.wait_for(b"First file")
                run(b":nestnew\r", b"Nest prompt")
                run(b"\rHold this turn.\x13", b"Draft kept")
                run(b"\x19", b"accepted")
                editor.wait_for(b"Nest is working")
                editor.send(b"\x03")  # Return to the transcript without sending.
                run(b":nestfork\r", b"after the running turn succeeds")
                # The terminal can repaint only parts of "queued" over the prior toast.
                run(b"\r", b"Fork from #")
                run(b":nestforkretry\r", b"Still queued")
                run(b":nestforkcancel\r", b"Nest fork canceled")
                run(b"\r", b"INSERT")
                run(b"Later revision\x19", b"accepted")
                run(b"iChange direction.\x1b[103;5u", b"accepted")
                editor.wait_for(b"Your Nest queue")
                editor.wait_for(b"direction.")

                def number(mode):
                    pattern = rb"#(\d+) " + mode + rb"[^\r\n]*queued"
                    editor.wait_until(lambda: re.search(pattern, editor.output),
                                      f"queued {mode.decode()} item with a number")
                    return re.search(pattern, editor.output)[1]

                follow_up, steer = number(b"Follow-up"), number(b"Steer")
                run(b":nestedit " + follow_up + b"\r", b"withdrawn;")
                editor.send(b" revised\x1b")
                run(b":nestcancel " + steer + b"\r", b"canceled")
                run(b"\x19", b"accepted")
                editor.send(b":qa\r")
                editor.finish()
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


def exercise_cache_warnings(args, root, original):
    socket = root / "measure.sock"
    commit = Event()

    def model_sample(entry, read):
        return {"kind": "model", "conversation": 7, "entry": entry, "message": 0,
                "provider": "fixture", "model": "model", "stopReason": "stop",
                "usage": {"input": 4096 - read, "cacheRead": read, "cacheWrite": 0}}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            prefix = "/installations/fixture/chats/7"
            entries = [{"id": entry, "conversationId": 7, "kind": "pi.assistant",
                        "model": [{"role": "assistant", "content": text}]}
                       for entry, text in [(10, "CachedResponse"), (20, "ResponseAfterMiss")]]
            done = commit.is_set()
            call = {"id": 11, "conversationId": 7, "kind": "pi.assistant", "model": [
                {"role": "assistant", "content": [{"type": "toolCall", "id": "fixture", "name": "inspect"}]}]}
            result = {"id": 12, "conversationId": 7, "kind": "pi.tool-result", "model": [
                {"role": "toolResult", "toolCallId": "fixture", "toolName": "inspect", "isError": False,
                 "content": [{"type": "text", "text": "NestToolResultOnly"}]}]}
            entries = [entries[0], call, result, entries[1]] if done else [entries[0], call]
            progress = {"busy": not done, "phase": "idle" if done else "running"}
            if not done:
                progress["generation"] = {"attempt": 1, "text": "PartialNestReply"}
                progress["tools"] = [{"callId": "fixture", "name": "inspect", "status": "running"}]
            routes = {
                "/identity": {"identity": "fixture"},
                f"{prefix}/view": {"conversation": {"id": 7}, "entries": entries, "before": None,
                                   "progress": progress},
                f"{prefix}/measurements?before=21": {"items": [model_sample(20, 0)], "before": 20},
                f"{prefix}/measurements?before=20": {"items": [model_sample(10, 4096)], "before": None},
            }
            body = routes.get(self.path)
            if body is None:
                self.send_error(404)
                return
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(body).encode())

    with UnixStreamServer(str(socket), Handler) as daemon:
        worker = Thread(target=daemon.serve_forever)
        worker.start()
        try:
            editor = Session(original, {"DEN_NEST_SOCKET": str(socket)}, binary=args.binary,
                             rows=42, columns=136)
            try:
                editor.wait_for(b"First file")
                editor.send(b":nest 7\r")
                editor.wait_for(b"PartialNestReply")
                editor.wait_for(b"Tool: inspect")
                editor.wait_for(b"running")
                assert b"ResponseAfterMiss" not in editor.output
                commit.set()
                editor.wait_for(b"NestToolResultOnly")
                editor.send(b":tabnew\r")
                since = len(editor.output)
                editor.send(b":nest 7\r")
                editor.wait_for(b"ResponseAfterMiss", since=since)
                editor.wait_for(b"NestToolResultOnly", since=since)
                warning = editor.output.index(b"Cache miss (estimated):", since)
                assert editor.output.index(b"CachedResponse", since) < warning
                assert 0 < editor.output[warning:].index(b"4096") < editor.output[warning:].index(b"ResponseAfterMiss")
                editor.send(b":qa\r")
                editor.finish()
            finally:
                editor.close()
        finally:
            daemon.shutdown()
            worker.join()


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

                    def attach(command, *, expected=None, draft=None):
                        since = len(editor.output)
                        editor.send(command)

                        # Den can repaint the toast in separate cursor-addressed runs.
                        toast = rb"Attached to(?: |\x1b\[\d+;\d+H)Nest #(\d+)(?=[ \x1b])"

                        def attached():
                            return re.search(toast, editor.output[since:])

                        editor.wait_until(attached, "Nest attachment confirmation")
                        session = int(attached()[1])
                        if expected is not None:
                            assert session == expected, (session, expected)
                        if draft is not None:
                            editor.wait_for(draft, since)
                        return session

                    def write_draft(text):
                        run(b"\r", b"INSERT")
                        # Paste in one input event so the PTY paints the full line at once.
                        run(b"\x1b[200~" + text + b"\x1b[201~", text)
                        run(b"\x03", b"NORMAL")

                    editor.wait_for(b"First file")
                    editor.send(b":tabnew\r")
                    run(f":vsplit {other}\r".encode(), b"Neighbor")
                    editor.send(b"\x1b[104;5u")  # Attach Nest in the left window.
                    run(b":nest\r", b"Nest sessions")
                    editor.send(b"\x1b")
                    create = f":nestnew {project}\r".encode()
                    first = attach(create)
                    assert sessions() == [first]
                    editor.wait_for(b"Nest prompt")
                    write_draft(b"parked-draft")
                    second = attach(create)
                    assert second != first and set(sessions()) == {first, second}
                    write_draft(b"ZZZ-OTHER")
                    attach(f":nest {first}\r".encode(), expected=first, draft=b"parked-draft")
                    attach(f":nest {second}\r".encode(), expected=second, draft=b"ZZZ-OTHER")
                    attach(f":nest {first}\r".encode(), expected=first, draft=b"parked-draft")
                    run(b"\r", b"INSERT")
                    editor.send(b"\x7f" * len("parked-draft"))
                    run(b"Record one effect.\r\r- Keep the **result**.\x19", b"accepted")
                    editor.send(b"\x03\x1b[108;5u")  # Transcript, then file pane; no focus steal on reply.
                    editor.wait_for(b"Recorded")
                    editor.send(b"iFOCUS_OK ")
                    editor.send(b"\x1b")
                    editor.send(b":w\r")
                    editor.wait_until(lambda: other.read_text().startswith("FOCUS_OK Neighbor content"),
                                      "save in the still-focused file split")
                    assert original.read_text() == "First file\n"
                    run(b"gg0ve na", b"nothing sent")
                    run(b"gg0wve nf", b"Attached to Nest")
                    tree = subprocess.check_output(["curl", "-qsS", "--fail", "--noproxy", "*",
                                                    "--unix-socket", str(socket),
                                                    f"http://localhost/chats/{first}/tree"])
                    child, = json.loads(tree)["branches"]
                    assert child["parent"] == first
                    editor.send(b"\x1b[104;5u")
                    run(b" nb", b"Nest branches")
                    run(b"\x1b[A\r", b"FOCUS_OK")
                    view = subprocess.check_output(["curl", "-qsS", "--fail", "--noproxy", "*",
                                                    "--unix-socket", str(socket),
                                                    f"http://localhost/chats/{first}/view"])
                    turn, = json.loads(view)["turns"]
                    turn_end = turn["last"]
                    run(b" nf", b"Current tip")
                    editor.wait_for(b"Turn #")
                    run(b"Turn", b"Record one effect. ")
                    run(b"\r", b"Attached to Nest")
                    tree = json.loads(subprocess.check_output(["curl", "-qsS", "--fail", "--noproxy", "*",
                                                               "--unix-socket", str(socket),
                                                               f"http://localhost/chats/{first}/tree"]))
                    assert len(tree["branches"]) == 2
                    historical, = [branch for branch in tree["branches"] if branch["id"] != child["id"]]
                    assert historical["parent"] == first
                    assert historical["at"] == turn_end
                    editor.send(b":qa\r")
                    editor.wait_for(b"Unsent Nest draft")
                    editor.send(b":qa!\r")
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

                known_sessions = set(sessions())
                startup = Session(original, {"DEN_NEST_SOCKET": str(socket)}, binary=args.binary,
                                  rows=27, columns=136, cwd=project)
                try:
                    startup.wait_for(b"First file")
                    startup.send(b":nestnew\r")
                    startup.wait_for(b"Nest #")
                    startup.wait_for(b"Nest prompt")
                    created, = set(sessions()) - known_sessions
                    startup.wait_for(f"Nest #{created}".encode())
                    startup.send(b":qa\r")
                    startup.finish()
                    assert set(sessions()) == known_sessions | {created}
                    assert (project / "effects.log").read_text().splitlines() == ["recorded"]
                finally:
                    startup.close()
            finally:
                if daemon.poll() is None:
                    daemon.terminate()
                    try:
                        daemon.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        daemon.kill()
                        daemon.wait()
        exercise_queue(args, root, project, original)
        exercise_cache_warnings(args, root, original)
    print("Nest PTY: startup, sessions, branches, exact forks, queued retry/cancel, annotations, parked drafts, prompt queues, cache warnings, split focus and terminal restoration OK")


if __name__ == "__main__":
    main()
