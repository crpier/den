# Fixture executed in a disposable directory. Never starts an agent turn.
import json
from pathlib import Path
import sys

model = "thinker"
level = "low"
name = None
fresh_attempts = 0
fresh = False
native = Path.cwd() / "existing.jsonl"
# Do not modify the old conversation on new_session or load it into the new session.
records = [json.loads(line) for line in native.read_text().splitlines()]
started = [record["message"] for record in records if record["type"] == "message"]

for line in sys.stdin:
    request = json.loads(line)
    command = request["type"]
    info = {"provider": "fixture", "id": model, "reasoning": True, "input": ["text"]}
    path = Path.cwd() / "fresh.jsonl" if fresh else native
    state = {
        "model": info,
        "thinkingLevel": level,
        "sessionFile": str(path),
        "sessionId": path.stem,
        "sessionName": name,
        "isStreaming": False,
        "isCompacting": False,
        "pendingMessageCount": 0,
    }
    response = {"id": request["id"], "type": "response", "command": command, "success": True}
    if command == "get_messages":
        response["data"] = {"messages": [] if fresh else started}
    elif command == "get_state":
        response["data"] = state
    elif command == "get_session_stats":
        response["data"] = {"sessionFile": str(path)}
    elif command == "get_commands":
        response["data"] = {"commands": []}
    elif command == "get_available_models":
        response["data"] = {"models": [{**info, "id": item} for item in ["next", "thinker"]]}
    elif command == "set_model":
        assert request["provider"] == "fixture" and request["modelId"] == "thinker"
        model, level = "thinker", "low"
        response["data"] = {**info, "id": model}
    elif command == "get_available_thinking_levels":
        response["data"] = {"levels": ["off", "low", "max"]}
    elif command == "set_thinking_level":
        assert request["level"] == "max"
        # Acknowledgment does not specify the applied level. Pi can clamp it.
        level = "low"
    elif command == "cycle_thinking_level":
        level = "max"
        response["data"] = {"level": level}
    elif command == "cycle_model":
        model, level = "next", "off"
        response["data"] = {"model": {**info, "id": model}, "thinkingLevel": level, "isScoped": False}
    elif command == "set_session_name":
        assert request["name"] == "Release planning"
        name = request["name"]
    elif command == "new_session":
        fresh_attempts += 1
        assert fresh_attempts <= 2
        assert "parentSession" not in request
        if fresh_attempts == 2:
            fresh = True
            name = None
        response["data"] = {"cancelled": not fresh}
    else:
        raise AssertionError(f"Unexpected RPC: {command}")
    print(json.dumps(response), flush=True)
