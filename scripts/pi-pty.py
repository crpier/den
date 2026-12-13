#!/usr/bin/env python3
"""Exercise Den with real offline Pi RPC and a private loopback model."""
import argparse
import fcntl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from queue import Queue
import re
import shutil
import struct
import tempfile
import termios
from threading import Event, Thread

from pty_session import Session


# The draft and model can appear before Pi is idle. Den only shows this
# status hint when the session is idle and has no pending submission.
PI_READY = b"Ctrl-y sends"


def text(content):
    if isinstance(content, str):
        return content
    return "\n".join(block.get("text", "") for block in content or [])


def fixture(root, server, **settings):
    agent = root / "pi"
    sessions = root / "sessions"
    checkout = root / "checkout"
    home = root / "home"
    for directory in (agent, sessions, checkout, home):
        directory.mkdir(mode=0o700, parents=True)
    models = {"providers": {"fixture": {"baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
                                       "api": "openai-completions", "apiKey": "local-fixture",
                                       "models": [{"id": "fixture-model", "reasoning": False, "contextWindow": 128000},
                                                  {"id": "chosen-model", "reasoning": False, "contextWindow": 128000}]}}}
    (agent / "models.json").write_text(json.dumps(models))
    (agent / "settings.json").write_text(json.dumps({"defaultProvider": "fixture", "defaultModel": "fixture-model", **settings}))
    (agent / "extensions").mkdir()
    env = {"HOME": str(home), "XDG_CACHE_HOME": str(home / "cache"), "XDG_DATA_HOME": str(home / "data"),
           "PI_OFFLINE": "1", "PI_CODING_AGENT_DIR": str(agent), "PI_CODING_AGENT_SESSION_DIR": str(sessions)}
    return env, agent, sessions, checkout


def repaint(editor, rows, columns, marker):
    # Ratatui emits changed cells only. Request a full redraw before checking
    # a line whose unchanged spaces or style runs may split it in the PTY.
    since = len(editor.output)
    fcntl.ioctl(editor.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))
    editor.wait_until(lambda: marker in re.sub(rb"\x1b\[[0-9;]*m", b"", editor.output[since:]), repr(marker))


def exercise(root, server, requests, middle, held, binary):
    env, agent, sessions, checkout = fixture(root, server)
    shutdown_log = root / "shutdown.log"
    edge_log = root / "edges.log"
    edge_release = root / "edge-release"
    (agent / "extensions" / "fixture.ts").write_text('''
import { appendFileSync, existsSync } from "node:fs";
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
            const deadline = Date.now() + 10000;
            while (!existsSync(process.env.DEN_PI_EDGE_RELEASE)) {
                if (Date.now() > deadline) throw new Error("Startup fixture was not released");
                await delay(25);
            }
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
    env.update(DEN_PI_SHUTDOWN_LOG=str(shutdown_log), DEN_PI_EDGE_LOG=str(edge_log),
               DEN_PI_EDGE_RELEASE=str(edge_release), DEN_PI_SHUTDOWN_MS="1400")
    file = checkout / "original.txt"
    file.write_text("ReferenceSource\n")
    editor = Session(file, env, binary=binary, rows=34, columns=150, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(b"Pi prompt")
        assert requests.empty(), "startup must never prompt Pi"
        editor.send(b"\r")
        editor.wait_for(b"fixture/fixture-model")
        editor.wait_for(PI_READY)
        editor.send(b"\x03  m")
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
        keeping = len(editor.output)
        editor.send(b"\rWaitingDraft\x13")
        editor.wait_for(b"Draft kept", since=keeping)
        assert requests.empty(), "Ctrl-s while streaming must not queue or steer"
        editor.send(b"\x03:tabnew " + str(file).encode() + b"\r")
        editor.wait_for(b"ReferenceSource")
        editor.send(b"ggV  a")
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
        editor.send(b"  c")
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
        editor.send(b"  s")
        editor.wait_for("Pi sessions · Current".encode())
        editor.wait_for(b"No saved Pi")
        repaint(editor, 56, 150, b"No saved Pi conversations here")
        assert b"Release planning" not in editor.output, "picker must default to the current checkout"
        editor.send(b"\x06")  # Ctrl-f shows all checkouts.
        editor.wait_for(b"Release planning")
        editor.wait_for(b"<1m")
        editor.send(b"\x03")
        editor.drain(0.2)
        assert requests.empty() and session_file.read_bytes() == previous
        assert not edge_log.exists() or "resumed-cwd=" not in edge_log.read_text()
        editor.send(b":pi " + str(checkout / "missing.jsonl").encode() + b"\r")
        editor.wait_for(b"Pi session file not found")
        reopened = len(editor.output)
        editor.send(b"  s")
        editor.wait_for("Pi sessions · Current".encode(), since=reopened)
        editor.send(b"\x06")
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
        editor.send(b"  c")
        editor.wait_for(b"Pi session closed")
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()

    extension_edges(file, env, requests, binary, checkout, edge_log, edge_release, shutdown_log)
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
        repaint(editor, 43, 150, b"Read tool-fixture.txt")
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
        repaint(editor, 43, 150, b"Read tool-fixture.txt")
        editor.wait_for(PI_READY)
        editor.send(b"\x03  t")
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
        editor.wait_for(b"Space Space t", since=coached)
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
        editor.send(b"  s")
        editor.wait_for("Pi sessions · Current".encode(), since=opened)
        editor.send(b"\x06")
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


def extension_edges(file, env, requests, binary, checkout, edge_log, edge_release, shutdown_log):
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
        steering = len(editor.output)
        editor.send(b"\r/probe-fixture\x07")
        editor.wait_for(b"No active Pi turn can accept this steer;", since=steering)
        assert "unexpected-probe" not in edge_log.read_text(), "steering must not execute a second extension command"
        assert requests.empty(), "refusing the steer must not send a model request"
        edge_release.touch()
        request = next_request(editor, requests)
        assert request[-1] == ("user", "DelayedTurn"), request
        editor.wait_for(b"SecondAnswer")
        assert "unexpected-probe" not in edge_log.read_text()
        # Removing the leading slash and sending as prose proves the rejected
        # steer left the draft in place without ever invoking the extension.
        editor.send(b"\x1b")
        editor.send(b"gg0x\x19")
        retained = next_request(editor, requests)
        assert retained[-1] == ("user", "probe-fixture"), retained
        editor.wait_for(b"RetainedSteerAnswer")
        assert "unexpected-probe" not in edge_log.read_text()
        compose(editor, b"/slow-fixture", b"\x19")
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


def next_request(editor, requests):
    editor.wait_until(lambda: not requests.empty(), "model request")
    return requests.get_nowait()


def paste(text):
    return b"\x1b[200~" + text + b"\x1b[201~"


def compose(editor, draft, action):
    # Separate Escape from the command so the PTY cannot decode it as Alt-:.
    editor.send(b"\x1b")
    editor.send(b":piprompt\r")
    editor.send(paste(draft) + action)


def exercise_queue(root, server, requests, release, binary):
    env, _, sessions, checkout = fixture(root, server, compaction={"enabled": False, "keepRecentTokens": 40})
    file = checkout / "reference.txt"
    file.write_text("QueueSnapshotOnly\n")
    (checkout / "queue-tool.txt").write_text("QueueToolResult\n")
    editor = Session(file, env, binary=binary, rows=34, columns=150, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(PI_READY)
        compose(editor, b"QueueInitial", b"\x19")
        initial = next_request(editor, requests)
        assert initial[-1] == ("user", "QueueInitial"), initial
        editor.wait_for(b"HeldQueueStream")

        compose(editor, b"QueueFirstFollow", b"\x19")
        compose(editor, b"QueueSteer", b"\x07")
        # A newly prepended steer may sit above the current queue viewport.
        editor.send(b"  ugg")
        editor.wait_for("Steer · Pi".encode())
        editor.send(b"\x1b")
        composing = len(editor.output)
        compose(editor, b"/compact CompactFocusToken", b"\x13")
        editor.wait_for(b"Draft kept", since=composing)
        assert b"Compact when idle" not in editor.output[composing:], "a kept /compact draft must not schedule work"
        editor.send(b"\x19")
        editor.wait_for(b"Compact when idle", since=composing)
        compose(editor, b"QueueLaterFollow", b"\x19")
        kept = len(editor.output)
        compose(editor, b"QueueKeptDraft", b"\x13")
        editor.wait_for(b"Draft kept", since=kept)

        editor.send(b"\x03:tabnew " + str(file).encode() + b"\r")
        editor.wait_for(b"QueueSnapshotOnly")
        editor.send(b"ggV  a")
        editor.wait_for(b"Annotation added to the Pi draft")
        assert requests.empty(), "no queued work should overlap the held model step"
        release.set()

        # Observe delivery at the model: a steer is part of the current turn,
        # then both follow-ups run in order, even the one queued after /compact.
        steered = next_request(editor, requests)
        assert steered[0] == ("user", "QueueInitial"), steered
        assert steered[-1] == ("user", "QueueSteer"), steered
        assert any(role == "tool" and content.strip() == "QueueToolResult" for role, content in steered), steered
        for expected in ["QueueFirstFollow", "QueueLaterFollow"]:
            request = next_request(editor, requests)
            assert request[-1] == ("user", expected), request
            assert not any("QueueKeptDraft" in content for _, content in request), request
        compact_request = next_request(editor, requests)
        compact_input = "\n".join(content for _, content in compact_request)
        assert "CompactFocusToken" in compact_input, compact_request
        assert compact_request[-1] != ("user", "/compact CompactFocusToken"), compact_request
        assert "QueueKeptDraft" not in compact_input and "QueueSnapshotOnly" not in compact_input, compact_request
        session_file, = sessions.glob("*.jsonl")
        editor.wait_until(lambda: '"type":"compaction"' in session_file.read_text(), "Pi's native compaction entry")
        saved = list(map(json.loads, session_file.read_text().splitlines()))
        compact_at, = [i for i, line in enumerate(saved) if line["type"] == "compaction"]
        assert "QueueCompactionSummary" in saved[compact_at]["summary"], saved[compact_at]["summary"]
        assert any(text(line["message"].get("content")) == "QueueLaterAnswer"
                   for line in saved[:compact_at] if line["type"] == "message"), "last follow-up must finish before compaction"

        reopened = len(editor.output)
        editor.send(b":pi\r")
        editor.wait_for(b"Pi compacted the conversation", since=reopened)
        repaint(editor, 35, 150, PI_READY)
        assert requests.empty(), "compaction must not submit the kept draft"
        editor.send(b"\x19")
        after = next_request(editor, requests)
        role, draft = after[-1]
        assert role == "user" and draft.startswith("QueueKeptDraft\n\n"), after
        assert "QueueSnapshotOnly" in draft, after
        assert any("QueueCompactionSummary" in content for _, content in after[:-1]), after
        editor.wait_until(lambda: "QueueDraftAnswer" in session_file.read_text(), "Pi's saved draft answer")
        editor.send(b"G")  # Return to the live tail rather than relying on scroll position.
        editor.wait_for(b"QueueDraftAnswer", since=reopened)
        editor.send(b":pi\r")
        repaint(editor, 34, 150, PI_READY)
        editor.send(b":qa\r")
        editor.finish()
    finally:
        release.set()
        editor.close()


def exercise_questions(root, server, requests, binary):
    env, agent, _, checkout = fixture(root, server)
    armed, release, answers = (root / name for name in ("armed", "release", "answers.json"))
    confirmed_cancellation = root / "confirmation-cancelled"
    env.update(DEN_PI_QUESTION_ARMED=str(armed), DEN_PI_QUESTION_RELEASE=str(release),
               DEN_PI_QUESTION_ANSWERS=str(answers), DEN_PI_CONFIRMATION_CANCELLED=str(confirmed_cancellation))
    (agent / "extensions" / "questions.ts").write_text('''
import { existsSync, writeFileSync } from "node:fs";
export default (pi) => {
    pi.registerCommand("ask-fixture", {
        description: "Exercise extension dialogs without a model turn",
        handler: async (_args, ctx) => {
            writeFileSync(process.env.DEN_PI_QUESTION_ARMED, "");
            // Give the PTY time to focus a source buffer before asking.
            const deadline = Date.now() + 10000;
            while (!existsSync(process.env.DEN_PI_QUESTION_RELEASE)) {
                if (Date.now() > deadline) throw new Error("Question fixture was not released");
                await new Promise(resolve => setTimeout(resolve, 25));
            }
            const selected = await ctx.ui.select("Choose a fixture color", ["Jade", "Quartz"]);
            const confirmed = await ctx.ui.confirm("Accept fixture color?", "Continue with the selected color?");
            const cancelledConfirmation = await ctx.ui.confirm("Cancel this confirmation", "Do not accept");
            writeFileSync(process.env.DEN_PI_CONFIRMATION_CANCELLED, "");
            const input = await ctx.ui.input("Name the fixture", "Short name");
            const multiline = await ctx.ui.editor("Describe the fixture", "Fixture prefill");
            const cancelled = await ctx.ui.input("Cancel this fixture input", "Do not reply");
            writeFileSync(process.env.DEN_PI_QUESTION_ANSWERS,
                JSON.stringify({selected, confirmed, cancelledConfirmation, input, multiline, cancelled: cancelled ?? null}));
            ctx.ui.notify("Fixture questions complete", "info");
        },
    });
};
''')
    file = checkout / "original.txt"
    file.write_text("QuestionSource\n")
    editor = Session(file, env, binary=binary, rows=30, columns=105, cwd=checkout, argument="--agent")
    try:
        editor.wait_for(PI_READY)
        compose(editor, b"/ask-fixture", b"\x13")
        editor.wait_for(b"Draft kept")
        assert not armed.exists(), "composing and keeping a slash command must not execute it"
        editor.send(b"\x19")
        editor.wait_until(armed.exists, "explicit invocation of the fixture command")
        editor.send(b"\x03:tabnew " + str(file).encode() + b"\r")
        editor.wait_for(b"QuestionSource")
        editor.send(b"I" + paste(b"Before-"))
        editor.wait_for(b"Before-")
        pending = len(editor.output)
        release.touch()
        editor.wait_for(b"Space Space q", since=pending)
        assert b"Choose a fixture color" not in editor.output[pending:], "background question stole focus"
        editor.send(b"After-\x1b")
        editor.send(b":w\r")
        editor.wait_until(lambda: file.read_text() == "Before-After-QuestionSource\n", "source edit finished while Pi waited")

        def open_question(title, since, ready=None):
            editor.wait_for(b"Space Space q", since=since)
            opened = len(editor.output)
            editor.send(b"  q")
            editor.wait_for(title, since=opened)
            if ready is not None:
                editor.wait_for(ready, since=opened)
            return len(editor.output)

        since = open_question(b"Choose a fixture color", pending)
        editor.send(b"Quartz\r")
        open_question(b"Accept fixture color?", since, ready=b"y Yes")
        repaint(editor, 2, 18, "Resize · Esc".encode())
        editor.send(b"y")
        # If hidden y advanced the extension, this confirmation cannot redraw.
        repaint(editor, 30, 108, b"y Yes")
        since = len(editor.output)
        editor.send(b"Y")
        open_question(b"Cancel this confirmation", since, ready=b"y Yes")
        repaint(editor, 2, 18, "Resize · Esc".encode())
        since = len(editor.output)
        editor.send(b"\x1b")
        editor.wait_until(confirmed_cancellation.exists, "confirmation cancelled while hidden")
        repaint(editor, 30, 108, b"Space Space q")
        since = open_question(b"Name the fixture", since)
        editor.send(b"OfflineFixture\x1b")
        editor.send(b"3aX\r")
        since = open_question(b"Describe the fixture", since)
        editor.send(b"\x1b")
        editor.send(b"3iX\x19")
        open_question(b"Cancel this fixture input", since)
        editor.send(b"\x03")
        editor.wait_until(lambda: answers.exists() and answers.stat().st_size > 0, "native extension's answers")
        assert json.loads(answers.read_text()) == {
            "selected": "Quartz", "confirmed": True, "cancelledConfirmation": False,
            "input": "OfflineFixtureXXX", "multiline": "XXXFixture prefill", "cancelled": None,
        }
        editor.send(b"aBackInSource-\x1b")
        editor.send(b":w\r")
        editor.wait_until(lambda: file.read_text() == "Before-After-BackInSource-QuestionSource\n", "source caret restored after answering")

        # Extension feedback is remembered even though Pi is in another tab.
        editor.send(b":messages\r")
        editor.wait_for(b"Fixture questions complete")
        assert requests.empty(), "running and answering a stock RPC extension must not send a model prompt"
        editor.send(b"\x1b")
        editor.send(b":qa\r")
        editor.finish()
    finally:
        editor.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/den"))
    parser.add_argument("--suite", choices=["all", "baseline", "queue", "questions"], default="all",
                        help="run all workflows or one focused group")
    args = parser.parse_args()
    if not shutil.which("pi"):
        parser.error("pi 1.10 or later is required on PATH")
    # Session inherits this process's environment. Keep tool lookup, the locale,
    # and testing temp space, but not provider credentials or personal config.
    portable = {key: value for key, value in os.environ.items()
                if key in {"PATH", "LANG", "TMPDIR", "TMP", "TEMP"} or key.startswith("LC_")}
    os.environ.clear()
    os.environ.update(portable)
    requests = Queue()
    middle = Event()
    held = Event()
    abort_release = Event()
    queue_release = Event()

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
            last = messages[-1]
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
                elif last in [("user", "InspectFixtureTool"), ("user", "QueueInitial")]:
                    path = "tool-fixture.txt"
                    if last[1] == "QueueInitial":
                        chunk({"role": "assistant", "content": "HeldQueueStream\n\n"})
                        if not queue_release.wait(timeout=20):
                            return
                        path = "queue-tool.txt"
                    chunk({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_fixture_read",
                           "type": "function", "function": {"name": "read", "arguments": json.dumps({"path": path})}}]})
                    chunk({}, "tool_calls")
                    self.wfile.write(b"data: [DONE]\n\n")
                    return
                elif "CompactFocusToken" in last[1] and last != ("user", "/compact CompactFocusToken"):
                    chunk({"role": "assistant", "content": "QueueCompactionSummary"})
                elif last == ("user", "probe-fixture"):
                    chunk({"role": "assistant", "content": "RetainedSteerAnswer"})
                elif last == ("user", "QueueSteer"):
                    chunk({"role": "assistant", "content": "QueueSteeredAnswer"})
                elif last == ("user", "QueueFirstFollow"):
                    chunk({"role": "assistant", "content": "QueueFirstAnswer"})
                elif last == ("user", "QueueLaterFollow"):
                    chunk({"role": "assistant", "content": "QueueLaterAnswer"})
                elif last[1].startswith("QueueKeptDraft"):
                    chunk({"role": "assistant", "content": "QueueDraftAnswer"})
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
        root = Path(temp).resolve()
        try:
            if args.suite in ("all", "baseline"):
                exercise(root / "baseline", server, requests, middle, held, args.binary)
                print("Pi PTY: native save/resume, session and model selection, metrics, streaming, draft recovery, extension edges and shutdown OK")
            if args.suite in ("all", "queue"):
                exercise_queue(root / "queue", server, requests, queue_release, args.binary)
                print("Pi PTY: steering, ordered follow-ups, compaction last and mixed draft preservation OK")
            if args.suite in ("all", "questions"):
                exercise_questions(root / "questions", server, requests, args.binary)
                print("Pi PTY: stock RPC questions, explicit submission, focus restoration and notification history OK")
        finally:
            middle.set()
            held.set()
            abort_release.set()
            queue_release.set()
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    main()
