#!/usr/bin/env python3
"""Exercise Den with real Pi 1.7 RPC and a private loopback model, no credentials."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from queue import Queue
import shutil
import tempfile
from threading import Event, Thread

from pty_session import Session


# The draft and model can appear before Pi is idle. Den only shows this
# status hint when the session is idle and has no pending submission.
PI_READY = b"Ctrl-y sends"


def text(content):
    if isinstance(content, str):
        return content
    return "\n".join(block.get("text", "") for block in content or [])


def exercise(root, server, requests, middle, held, binary):
    agent = root / "pi"
    sessions = root / "sessions"
    checkout = root / "checkout"
    for directory in (agent, sessions, checkout):
        directory.mkdir(mode=0o700)
    models = {"providers": {"fixture": {"baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
                                       "api": "openai-completions", "apiKey": "local-fixture",
                                       "models": [{"id": "fixture-model", "reasoning": False, "contextWindow": 128000},
                                                  {"id": "chosen-model", "reasoning": False, "contextWindow": 128000}]}}}
    (agent / "models.json").write_text(json.dumps(models))
    (agent / "settings.json").write_text(json.dumps({"defaultProvider": "fixture", "defaultModel": "fixture-model"}))
    shutdown_log = root / "shutdown.log"
    edge_log = root / "edges.log"
    extensions = agent / "extensions"
    extensions.mkdir()
    (extensions / "fixture.ts").write_text('''
import { appendFileSync } from "node:fs";
export default (pi) => {
    const delay = (ms) => new Promise(resolve => setTimeout(resolve, ms));
    const mark = (what) => appendFileSync(process.env.DEN_PI_EDGE_LOG, what + "\\n");
    pi.on("session_start", (_event, ctx) => {
        if (process.env.DEN_PI_CHECK_RESUME === "yes") mark("resumed-cwd=" + ctx.cwd);
        if (process.env.DEN_PI_STARTUP_TURN === "yes") pi.sendUserMessage("AbortThisTurn");
    });
    pi.on("before_agent_start", async (event) => {
        if (event.prompt === "DelayedTurn") {
            mark("before-agent-start");
            await delay(3500);
        }
    });
    pi.registerCommand("schedule-fixture", {
        description: "Start a turn after the command response",
        handler: async () => { setTimeout(() => pi.sendUserMessage("DelayedTurn"), 600); },
    });
    pi.registerCommand("probe-fixture", {
        description: "Record any accidental dispatch",
        handler: async () => { mark("unexpected-probe"); },
    });
    pi.registerCommand("slow-fixture", {
        description: "Acknowledge after Den's warning deadline",
        handler: async () => {
            mark("slow-start");
            await delay(11500);
            mark("slow-finish");
        },
    });
    pi.registerCommand("hold-fixture", {
        description: "Start a turn from an extension",
        handler: async () => { pi.sendUserMessage("AbortThisTurn"); },
    });
    pi.on("agent_settled", () => {
        // Same saved-entry schema as the native Pi turn-stats extension.
        pi.appendEntry("turn-stats", {durationMs: 2345, outputTokens: 9,
            tokensPerSecond: 234.5, averageTtftMs: 37, estimatedCostUsd: 0.0009, endedAt: 3723000});
    });
    pi.on("session_shutdown", async () => {
        await delay(Number(process.env.DEN_PI_SHUTDOWN_MS ?? "0"));
        appendFileSync(process.env.DEN_PI_SHUTDOWN_LOG, "closed\\n");
    });
};
''')
    env = {"PI_OFFLINE": "1", "PI_CODING_AGENT_DIR": str(agent), "PI_CODING_AGENT_SESSION_DIR": str(sessions),
           "DEN_PI_SHUTDOWN_LOG": str(shutdown_log), "DEN_PI_EDGE_LOG": str(edge_log), "DEN_PI_SHUTDOWN_MS": "1400"}
    file = checkout / "original.txt"
    file.write_text("ReferenceSource\n")
    editor = Session(file, env, binary=binary, rows=34, columns=150, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(b"Pi prompt")
        assert requests.empty(), "startup must never prompt Pi"
        editor.send(b"\r")
        editor.wait_for(b"fixture/fixture-model")
        editor.wait_for(PI_READY)
        editor.send(b"\x03 pm")
        editor.wait_for(b"fixture/fixture-model")
        editor.send(b"chosen-model")
        # The query highlight splits the matching model label into separate SGR runs.
        editor.drain(0.35)
        editor.send(b"\r")
        editor.wait_for(b"Pi model: fixture/chosen-model")
        assert requests.empty(), "changing models must not send a prompt"
        composing = len(editor.output)
        editor.send(b"\r")
        editor.wait_for(b"fixture/chosen-model", since=composing)
        editor.send(b"\x1b[200~first line\nHoldFirstTurn\x1b[201~\x13")
        editor.wait_for(b"Draft kept")
        assert requests.empty(), "Ctrl-s must never send a prompt"
        editor.send(b"\x19")
        request = requests.get(timeout=8)
        assert request[-1] == ("user", "first line\nHoldFirstTurn"), request
        editor.wait_for(b"StreamingPart")
        editor.wait_for("━━ Pi".encode())
        editor.wait_for("━━ You".encode())
        middle.set()
        editor.wait_for(b"MiddleChunk")
        editor.send(b"\rWaitingDraft\x19")
        editor.wait_for(b"the draft was kept")
        assert requests.empty(), "second submit must not queue or steer"
        editor.send(b"\x03:tabnew " + str(file).encode() + b"\r")
        editor.wait_for(b"ReferenceSource")
        editor.send(b"ggV pa")
        editor.wait_for(b"Annotation added to the Pi draft")
        assert requests.empty(), "annotation must not send"
        held.set()
        session_file, = sessions.glob("*.jsonl")
        editor.wait_until(lambda: "FinalAnswer" in session_file.read_text(), "Pi's native saved answer")
        editor.send(b"Istill-here-\x1b")
        editor.send(b":w\r")
        editor.wait_until(lambda: file.read_text().startswith("still-here-ReferenceSource"), "file focus preserved")
        reopened = len(editor.output)
        editor.send(b":pi\r")
        editor.wait_for(b"Pi prompt", since=reopened)
        editor.send(b"\x03G")
        editor.wait_for(b"FinalAnswer")
        editor.send(b"\r\x19")
        request = requests.get(timeout=8)
        assert request[-1][0] == "user" and request[-1][1].startswith("WaitingDraft\n\n"), request
        assert "ReferenceSource" in request[-1][1], request
        assert "still-here-" not in request[-1][1], "annotation is a snapshot"
        assert "FinalAnswer" in str(request[:-1]), request
        editor.wait_for(b"SecondAnswer")
        editor.wait_for(b"TTFT")
        editor.wait_for(b"R128")
        editor.wait_for(b"234.5")
        editor.drain(0.3)
        editor.send(b"\r/hold-fixture\x19")
        request = requests.get(timeout=8)
        assert request[-1] == ("user", "AbortThisTurn"), request
        editor.wait_for(b"AbortStream")
        editor.send(b":pi " + str(session_file).encode() + b"\r")
        editor.wait_for(b"before switching sessions")
        editor.send(b":piclose\r")
        editor.wait_for(b"Wait for Pi to settle")
        editor.send(b":piabort\r")
        editor.wait_until(lambda: '"stopReason":"aborted"' in session_file.read_text(), "Pi's saved abort")
        editor.drain(0.3)
        editor.send(b":piname Release planning\r")
        editor.wait_until(lambda: any(entry.get("type") == "session_info" and entry.get("name") == "Release planning"
                                     for entry in map(json.loads, session_file.read_text().splitlines())),
                          "Pi's native session name")
        editor.drain(0.2)
        assert requests.empty(), "naming must not send a prompt"
        editor.send(b" pc")
        editor.wait_for(b"Pi session closed")
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()

    saved = [json.loads(line) for line in session_file.read_text().splitlines()]
    assert saved[0]["cwd"] == str(checkout)
    assert any(line.get("type") == "model_change" and line.get("modelId") == "chosen-model" for line in saved)
    other = root / "other-checkout"
    other.mkdir()
    other_file = other / "other.txt"
    other_file.write_text("DifferentCheckoutSource\n")
    editor = Session(other_file, {**env, "DEN_PI_CHECK_RESUME": "yes"},
                     binary=binary, rows=55, columns=150, cwd=other)
    try:
        editor.wait_for(b"DifferentCheckoutSource")
        previous = session_file.read_bytes()
        editor.send(b" ps")
        editor.wait_for(b"Release planning")
        editor.wait_for(b"<1m")
        editor.send(b"\x03")
        editor.drain(0.2)
        assert requests.empty() and session_file.read_bytes() == previous
        assert not edge_log.exists() or "resumed-cwd=" not in edge_log.read_text()
        editor.send(b":pi " + str(checkout / "missing.jsonl").encode() + b"\r")
        editor.wait_for(b"Pi session file not found")
        reopened = len(editor.output)
        editor.send(b" ps")
        editor.wait_for(b"Release planning", since=reopened)
        editor.send(b"Release planning")
        editor.drain(0.25)
        editor.send(b"\r")
        editor.wait_until(lambda: edge_log.exists() and f"resumed-cwd={checkout}" in edge_log.read_text(), "Pi restored the selected session's cwd")
        editor.wait_for(PI_READY)
        editor.send(b"G")
        editor.wait_for(b"SecondAnswer")
        editor.wait_for(b"234.5")
        editor.wait_for(b"R128")
        assert requests.empty(), "resuming must not prompt Pi"
        editor.send(b"\r")
        # The resumed state may arrive before or after focus enters the draft.
        editor.wait_for(b"fixture/chosen-model")
        editor.send(b"ParkedDraft123\x1b")
        editor.send(b":tabclose\r")
        closed = len(editor.output)
        editor.send(b":piprompt\r")
        editor.wait_for(b"rkedDraft123", since=closed)
        editor.send(b"\x1b")
        editor.send(b"ggdG3iABC\x19")
        request = requests.get(timeout=8)
        assert request[-1] == ("user", "ABCABCABC"), request
        editor.wait_until(lambda: "ABCABCABC" in session_file.read_text(), "counted draft sent")
        editor.drain(0.4)
        editor.send(b":qa\r")
        editor.finish()
        assert shutdown_log.read_text().splitlines() == ["closed", "closed"], "quit must run Pi's shutdown hook"
    finally:
        editor.close()
    assert list(sessions.glob("*.jsonl")) == [session_file], "resume created a duplicate session"

    oversized = checkout / "oversized.jsonl"
    with oversized.open("w") as output:
        for entry in saved:
            output.write(json.dumps(entry) + "\n")
        output.write(json.dumps({"type": "message", "id": "f00dba11", "parentId": saved[-1]["id"],
                                 "timestamp": saved[-1]["timestamp"],
                                 "message": {"role": "toolResult", "toolName": "fixture-tool", "toolCallId": "fixture",
                                             "content": [{"type": "text", "text": "a" * (17 * 1024 * 1024)}],
                                             "isError": False, "timestamp": 1733234401000}}) + "\n")
    editor = Session(file, env, binary=binary, rows=34, columns=150, cwd=checkout)
    try:
        editor.wait_for(b"ReferenceSource")
        editor.send(b":pi " + str(oversized).encode() + b"\r")
        editor.wait_for(b"RPC")
        editor.wait_for(PI_READY)
        editor.send(b" pc")
        editor.wait_for(b"Pi session closed")
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()

    extension_edges(file, env, requests, binary, checkout, edge_log, shutdown_log)
    tool_session = tool_history(file, env, requests, binary, checkout)
    switch_sessions(other_file, env, requests, binary, tool_session)


def tool_history(file, env, requests, binary, checkout):
    sessions = Path(env["PI_CODING_AGENT_SESSION_DIR"])
    known = set(sessions.glob("*.jsonl"))
    (checkout / "tool-fixture.txt").write_text("FixtureToolResultOnly\n")
    editor = Session(file, env, binary=binary, rows=42, columns=150, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(b"Pi prompt")
        editor.send(b"\r")
        editor.wait_for(b"fixture/fixture-model")
        editor.wait_for(PI_READY)
        editor.send(b"InspectFixtureTool\x19")
        assert requests.get(timeout=8)[-1] == ("user", "InspectFixtureTool")
        role, result = requests.get(timeout=8)[-1]
        assert role == "tool" and result.strip() == "FixtureToolResultOnly", (role, result)
        role, result = requests.get(timeout=8)[-1]
        assert role == "tool" and result.strip() == "BashPreviewLine\nBashFullOutputOnly", (role, result)
        editor.wait_for(b"ToolHistoryAnswer")
        editor.wait_for(b"Read tool-fixture.txt")
        assert b"FixtureToolResultOnly" not in editor.output
        assert b"BashFullOutputOnly" not in editor.output
        editor.drain(0.3)
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()
    session, = set(sessions.glob("*.jsonl")) - known
    editor = Session(file, env, binary=binary, rows=42, columns=150, cwd=checkout)
    try:
        editor.wait_for(b"ReferenceSource")
        editor.send(b":pi " + str(session).encode() + b"\r")
        editor.wait_for(b"ToolHistoryAnswer")
        editor.wait_for(b"Read tool-fixture.txt")
        editor.wait_for(PI_READY)
        editor.send(b"\x03 pt")
        editor.wait_for(b"1 command")
        editor.send(b"gg/1 command\r")
        editor.drain(0.35)
        reopened = len(editor.output)
        editor.send(b"\r")
        editor.wait_for(b"Tool: bash", since=reopened)
        editor.send(b"/Tool: bash\r")
        editor.drain(0.35)
        expanded = len(editor.output)
        editor.send(b"\r")
        editor.wait_for(b"Timeout:", since=expanded)
        editor.wait_for(b"8s", since=expanded)
        editor.wait_for(b"Output", since=expanded)
        editor.wait_for(b"BashFullOutputOnly", since=expanded)
        assert b"FixtureToolResultOnly" not in editor.output, "read contents must stay hidden"
        assert requests.empty(), "folding and loading tool history must not run a tool"
        coached = len(editor.output)
        editor.send(b":pitools\r")
        editor.wait_for(b"Space pt", since=coached)
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()
    return session


def switch_sessions(file, env, requests, binary, tools):
    before = set(tools.parent.glob("*.jsonl"))
    switch_log = file.parent / "switch-shutdown.log"
    env = {**env, "DEN_PI_SHUTDOWN_LOG": str(switch_log), "DEN_PI_SHUTDOWN_MS": "500"}
    editor = Session(file, env, binary=binary, rows=55, columns=150, cwd=file.parent)
    try:
        editor.wait_for(b"DifferentCheckoutSource")
        editor.send(b":pi " + str(tools).encode() + b"\r")
        editor.wait_for(b"ToolHistoryAnswer")
        editor.wait_for(PI_READY)
        editor.send(b":pi " + str(file.parent / "missing.jsonl").encode() + b"\r")
        editor.wait_for(b"Pi session file not found")
        assert not switch_log.exists(), "invalid path must not close the attached Pi"

        opened = len(editor.output)
        editor.send(b" ps")
        editor.wait_for(b"Release planning", since=opened)
        editor.send(b"Release planning")
        editor.drain(0.25)
        editor.send(b"\r")
        editor.wait_for(b"SecondAnswer", since=opened)
        assert switch_log.read_text().splitlines() == ["closed"], "old Pi must exit before the selected session launches"
        # The old session's hint can repaint while the picker closes.
        editor.wait_for(PI_READY, since=editor.output.index(b"SecondAnswer", opened))

        opened = len(editor.output)
        editor.send(b":pi " + str(tools).encode() + b"\r")
        editor.wait_for(b"ToolHistoryAnswer", since=opened)
        assert switch_log.read_text().splitlines() == ["closed", "closed"]
        assert requests.empty(), "switching must not send prompts or replay tools"
        assert set(tools.parent.glob("*.jsonl")) == before, "switching must not create sessions"
        editor.wait_for(PI_READY, since=editor.output.index(b"ToolHistoryAnswer", opened))
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()


def extension_edges(file, env, requests, binary, checkout, edge_log, shutdown_log):
    editor = Session(file, {**env, "DEN_PI_STARTUP_TURN": "yes"}, binary=binary,
                     rows=42, columns=150, cwd=checkout, argument="--agent")
    try:
        assert requests.get(timeout=8)[-1] == ("user", "AbortThisTurn")
        editor.wait_for(b"AbortStream")
        editor.send(b":qa\r")
        editor.wait_for(b"use :piabort or :qa!")
        editor.send(b":piabort\r")
        editor.wait_for(b"aborted")
        editor.drain(0.3)
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()

    editor = Session(file, env, binary=binary, rows=42, columns=150, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(PI_READY)
        editor.send(b"\r/schedule-fixture\x19")
        editor.wait_until(lambda: edge_log.exists() and "before-agent-start" in edge_log.read_text(), "Pi before-agent-start hook")
        assert requests.empty(), "model has not started yet"
        editor.send(b"\r/probe-fixture\x19")
        editor.wait_for(b"Draft kept")
        assert "unexpected-probe" not in edge_log.read_text(), "second slash command ran before Pi's agent_start"
        assert requests.get(timeout=8)[-1] == ("user", "DelayedTurn")
        editor.wait_for(b"SecondAnswer")
        editor.drain(0.3)
        editor.send(b"\r\x1b")
        editor.send(b"ggdGi/slow-fixture\x19")
        editor.wait_until(lambda: "slow-start" in edge_log.read_text(), "start of long Pi command")
        editor.drain(5)
        editor.wait_for(b"Still waiting for Pi to acknowledge")
        editor.wait_until(lambda: "slow-finish" in edge_log.read_text(), "completion of long Pi command")
        editor.drain(0.3)
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()

    closed = shutdown_log.read_text()
    editor = Session(file, {**env, "DEN_PI_SHUTDOWN_MS": "7000"}, binary=binary,
                     rows=34, columns=150, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(PI_READY)
        editor.send(b":piclose\r")
        editor.wait_for(b"Pi shutdown timed out")
        assert shutdown_log.read_text() == closed, "a forced shutdown was reported as orderly"
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/den"))
    args = parser.parse_args()
    if not shutil.which("pi"):
        parser.error("pi 1.7 or later is required on PATH")
    requests = Queue()
    middle = Event()
    held = Event()
    abort_release = Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers["content-length"])))
            messages = [(entry["role"], text(entry.get("content"))) for entry in data["messages"]
                        if entry["role"] != "system"]
            if "HoldFirstTurn" in messages[-1][1]:
                assert data["model"] == "chosen-model", "the next prompt must use the selected model"
            requests.put(messages)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def chunk(delta, reason=None, usage=None):
                body = {"id": "fixture", "object": "chat.completion.chunk", "created": 1,
                        "model": data["model"], "choices": [{"index": 0, "delta": delta,
                                                                "finish_reason": reason}]}
                if usage is not None:
                    body["usage"] = usage
                self.wfile.write(f"data: {json.dumps(body)}\n\n".encode())
                self.wfile.flush()

            try:
                if "HoldFirstTurn" in messages[-1][1]:
                    chunk({"role": "assistant", "content": "StreamingPart\n\n"})
                    if not middle.wait(timeout=12):
                        return
                    chunk({"content": "MiddleChunk\n\n"})
                    if not held.wait(timeout=12):
                        return
                    chunk({"content": "FinalAnswer"})
                elif "AbortThisTurn" in messages[-1][1]:
                    chunk({"role": "assistant", "content": "AbortStream"})
                    abort_release.wait(timeout=12)
                    return
                elif messages[-1] == ("user", "InspectFixtureTool"):
                    chunk({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_fixture_read",
                           "type": "function", "function": {"name": "read", "arguments": '{"path":"tool-fixture.txt"}'}}]})
                    chunk({}, "tool_calls")
                    self.wfile.write(b"data: [DONE]\n\n")
                    return
                elif messages[-1][0] == "tool" and messages[-1][1].strip() == "FixtureToolResultOnly":
                    args = json.dumps({"command": "# fixture\nprintf '%s\\n' BashPreviewLine BashFullOutputOnly", "timeout": 8})
                    chunk({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_fixture_bash",
                           "type": "function", "function": {"name": "bash", "arguments": args}}]})
                    chunk({}, "tool_calls")
                    self.wfile.write(b"data: [DONE]\n\n")
                    return
                elif messages[-1][0] == "tool":
                    chunk({"role": "assistant", "content": "ToolHistoryAnswer"})
                else:
                    chunk({"role": "assistant", "content": "SecondAnswer"})
                chunk({}, "stop", {"prompt_tokens": 81, "completion_tokens": 9, "total_tokens": 90,
                                   "prompt_tokens_details": {"cached_tokens": 64}})
                self.wfile.write(b"data: [DONE]\n\n")
            except (BrokenPipeError, ConnectionResetError):
                # The editor may close after a failed test.
                pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server, tempfile.TemporaryDirectory(prefix="den-pi-") as temp:
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            exercise(Path(temp), server, requests, middle, held, args.binary)
        finally:
            middle.set()
            held.set()
            abort_release.set()
            server.shutdown()
            worker.join()
    print("Pi PTY: native save/resume and session switching, model selection, turn and session metrics, streaming and turn headers, serial preflight, startup/slow extensions, draft recovery, graceful/forced shutdown OK")


if __name__ == "__main__":
    main()
