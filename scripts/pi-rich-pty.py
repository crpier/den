#!/usr/bin/env python3
"""Exercise rich Pi drafts and follow-up retraction with real offline Pi RPC."""
import argparse
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from queue import Queue
import runpy
import shutil
import struct
import tempfile
from threading import Event, Thread
import zlib

from pty_session import Session


# Reuse the standalone PTY harness without running its other workflows.
_harness = runpy.run_path(str(Path(__file__).with_name("pi-pty.py")))
PI_READY = _harness["PI_READY"]
compose = _harness["compose"]
fixture = _harness["fixture"]
next_request = _harness["next_request"]

IMAGE_PROSE = "Compare these two fixture images."
RETRACTED = "RetractThisFollowUp"
REMAINING = "DeliverThisFollowUp"
KEPT = "KeepThisDraftIntact"


def png(width, height, rgb):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    scanline = b"\x00" + bytes(rgb) * width
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(scanline * height))
            + chunk(b"IEND", b""))


def configure_models(agent):
    path = agent / "models.json"
    data = json.loads(path.read_text())
    text, image = data["providers"]["fixture"]["models"]
    text["input"] = ["text"]
    image["input"] = ["text", "image"]
    path.write_text(json.dumps(data))


def provider(release, requests):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers["content-length"])))
            requests.put(data)
            content = data["messages"][-1]["content"]
            last = content if isinstance(content, str) else next(
                (part["text"] for part in content if part["type"] == "text"), ""
            )
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def chunk(delta, reason=None):
                body = {"id": "fixture", "object": "chat.completion.chunk", "created": 1,
                        "model": data["model"], "choices": [{"index": 0, "delta": delta,
                                                                "finish_reason": reason}]}
                self.wfile.write(f"data: {json.dumps(body)}\n\n".encode())
                self.wfile.flush()

            try:
                if last == IMAGE_PROSE:
                    chunk({"role": "assistant", "content": "HeldRichStream\n\n"})
                    if not release.wait(45):
                        return  # The PTY will fail waiting for the explicit completion below.
                    chunk({"content": "ImageTurnComplete"})
                else:
                    answer = "RemainingFollowUpComplete" if last == REMAINING else "RecoveredDraftComplete"
                    chunk({"role": "assistant", "content": answer})
                chunk({}, "stop")
                self.wfile.write(b"data: [DONE]\n\n")
            except (BrokenPipeError, ConnectionResetError):
                pass  # The PTY may close after a failed assertion.

    return Handler


def send_stashed_images(editor, checkout, requests):
    images = [
        ("first-shade.png", png(6, 4, (220, 30, 95))),
        ("second-shade.png", png(4, 7, (18, 110, 235))),
    ]
    # Both labels go before the prose, in attachment order, not after a newline.
    compose(editor, IMAGE_PROSE.encode(), b"\x1b")
    editor.send(b"0")
    for name, payload in images:
        path = checkout / name
        path.write_bytes(payload)
        since = len(editor.output)
        editor.send(b":piattach " + name.encode() + b"\r")
        editor.wait_for(b"Image attached", since=since)
        path.unlink()  # The retained draft must own a snapshot, not reread the path.
    editor.send(b":pistash\r")
    editor.wait_for(b"Stashed Pi draft in [a]")
    editor.send(b":pistash\r")
    editor.wait_for(b"Pi draft is empty")
    editor.send(b'"ap')
    assert requests.empty(), "attaching, stashing and putting must not send"

    editor.send(b"\x19")
    editor.wait_for(b"does not advertise image")
    assert requests.empty(), "image refusal on the text-only model must not send anything"

    since = len(editor.output)
    editor.send(b":pimodelnext\r")  # The private fixture exposes only these two models.
    editor.wait_for(b"chosen-model", since=since)
    assert requests.empty(), "selecting an image-capable model must not send the restored draft"

    editor.send(b"\x19")
    request = next_request(editor, requests)
    assert request["model"] == "chosen-model", request["model"]
    message = request["messages"][-1]
    assert message["role"] == "user" and isinstance(message["content"], list), message
    prose = [part["text"] for part in message["content"] if part["type"] == "text"]
    urls = [part["image_url"]["url"] for part in message["content"] if part["type"] == "image_url"]
    assert prose == [IMAGE_PROSE], f"attachment labels leaked into prose: {prose!r}"
    assert len(urls) == len(images) and len(message["content"]) == 1 + len(images), message
    for url, (name, original) in zip(urls, images):
        mime, encoded = url.split(",", 1)
        assert mime == "data:image/png;base64", mime
        assert base64.b64decode(encoded, validate=True) == original, f"payload/order mismatch for {name}"
    editor.wait_for(b"HeldRichStream")


def user_text(request):
    message = request["messages"][-1]
    assert message["role"] == "user", message
    content = message["content"]
    if isinstance(content, str):
        return content
    block, = content
    assert block["type"] == "text", block
    return block["text"]


def wait_for_saved_reply(editor, sessions, answer):
    # The terminal may update individual cells; a reply need not appear as
    # one contiguous substring in PTY output. Observe Pi's native record.
    editor.wait_until(
        lambda: any(answer in session.read_bytes() for session in sessions.glob("*.jsonl")),
        f"Pi's saved reply {answer!r}",
    )


def retract_follow_up(editor, requests, release, sessions):
    for follow_up in (RETRACTED, REMAINING):
        since = len(editor.output)
        compose(editor, follow_up.encode(), b"\x19")
        editor.wait_for(b"Pi follow-up queued in Den", since=since)
    since = len(editor.output)
    compose(editor, KEPT.encode(), b"\x13")
    editor.wait_for(b"Draft kept", since=since)
    editor.send(b"\x1b")

    since = len(editor.output)
    editor.send(b":piqueue\r")
    editor.wait_for(b"Esc draft", since=since)
    editor.send(b"ggdd")  # The first queued message, not the current draft.
    editor.wait_for(b"Pi follow-up retracted")
    editor.send(b"\x1b")
    editor.send(b"p")
    assert requests.empty(), "queueing, retracting and putting must not overlap the held model step"

    since = len(editor.output)
    release.set()
    request = next_request(editor, requests)
    assert user_text(request) == REMAINING, request["messages"][-1]
    assert RETRACTED not in json.dumps(request["messages"]), "the removed follow-up reached Pi"
    assert KEPT not in json.dumps(request["messages"]), "the kept draft reached Pi without submission"
    wait_for_saved_reply(editor, sessions, b"ImageTurnComplete")
    wait_for_saved_reply(editor, sessions, b"RemainingFollowUpComplete")
    editor.wait_for(PI_READY, since=since)
    assert requests.empty(), "putting the retracted message into a draft must not schedule it"

    editor.send(b"\x19")
    request = next_request(editor, requests)
    assert user_text(request) == f"{KEPT}\n{RETRACTED}\n", request["messages"][-1]
    since = len(editor.output)
    editor.send(b":pi\r")
    wait_for_saved_reply(editor, sessions, b"RecoveredDraftComplete")
    editor.wait_for(PI_READY, since=since)
    editor.send(b":qa\r")
    editor.finish()
    assert requests.empty(), "no extra submission should follow the explicitly sent draft"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/den"))
    args = parser.parse_args()
    if not shutil.which("pi"):
        parser.error("pi 1.10 or later is required on PATH")
    # Session inherits the environment; no provider credentials, desktop or personal config.
    portable = {key: value for key, value in os.environ.items()
                if key in {"PATH", "LANG", "TMPDIR", "TMP", "TEMP"} or key.startswith("LC_")}
    os.environ.clear()
    os.environ.update(portable)
    requests = Queue()
    release = Event()
    with ThreadingHTTPServer(("127.0.0.1", 0), provider(release, requests)) as server, \
            tempfile.TemporaryDirectory(prefix="den-pi-rich-") as temp:
        env, agent, sessions, checkout = fixture(Path(temp).resolve(), server, compaction={"enabled": False})
        configure_models(agent)
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            editor = Session(checkout / "unused.txt", env, binary=args.binary, rows=34,
                             columns=150, cwd=checkout, argument="--agent")
            try:
                editor.wait_for(PI_READY)
                send_stashed_images(editor, checkout, requests)
                retract_follow_up(editor, requests, release, sessions)
            finally:
                release.set()
                editor.close()
        finally:
            server.shutdown()
            worker.join()
    print("Pi rich PTY: ordered image bytes, text-only refusal, stash/restore and follow-up retraction OK")


if __name__ == "__main__":
    main()
