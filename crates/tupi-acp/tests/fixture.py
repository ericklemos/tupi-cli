import json
import sys


def receive():
    return json.loads(sys.stdin.readline())


def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def result(request, value):
    send({"id": request["id"], "result": value})


def delta(text, session="main"):
    send(
        {
            "method": "session/update",
            "params": {
                "sessionId": session,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                },
            },
        }
    )


def permission(sparse=False):
    tool = {
        "toolCallId": "tool", "title": "Escrever", "kind": "edit",
        "locations": [{"path": "/tmp/projeto/arquivo.md"}],
    }
    if not sparse:
        tool["rawInput"] = {"command": "comando de exemplo"}
        tool["content"] = [{"type": "diff", "path": "/tmp/projeto/arquivo.md", "newText": "novo conteúdo"}]
    send(
        {
            "id": "approval",
            "method": "session/request_permission",
            "params": {
                "sessionId": "main",
                "toolCall": tool,
                "options": [
                    {"optionId": "no-forever", "name": "Negar sempre", "kind": "reject_always"},
                    {"optionId": "yes-forever", "name": "Permitir sempre", "kind": "allow_always"},
                    {"optionId": "yes", "name": "Uma vez", "kind": "allow_once"},
                    {"optionId": "no", "name": "Negar", "kind": "reject_once"},
                ],
            },
        }
    )


mode, cwd, *rest = sys.argv[1:]
marker = rest[0] if rest else None
init = receive()
assert init["method"] == "initialize" and init["params"]["protocolVersion"] == 1
result(init, {"protocolVersion": 42 if mode == "version" else 1})
if mode == "version":
    sys.exit()

create = receive()
assert create["method"] == "session/new"
assert create["params"]["cwd"] == cwd
assert create["params"]["mcpServers"] == [
    {"name": "tupi-docs", "command": "/tmp/tupi", "args": ["__mcp-docs", cwd], "env": []}
]
if mode == "auth":
    send({"id": create["id"], "error": {"code": -32000, "message": "private-fixture"}})
    sys.exit()
if mode in ("notice", "setup-notice"):
    assert init["params"]["clientCapabilities"]["session"]["notices"] == {}
    notice_message = {
        "method": "session/update",
        "params": {"sessionId": "main", "update": {
            "sessionUpdate": "notice", "severity": "warning",
            "title": "tupi-docs indisponível", "description": "A sessão continua.",
        }},
    }
    if mode == "setup-notice":
        send(notice_message)
result(create, {"sessionId": "main"})
if mode == "notice":
    send(notice_message)

first = receive()
assert first["method"] == "session/prompt"
assert first["params"] == {
    "sessionId": "main",
    "prompt": [{"type": "text", "text": "primeiro"}],
}
if mode == "eof":
    sys.exit()
if mode == "flood":
    for _ in range(160):
        delta("flood")
    with open(marker, "w") as file:
        file.write("ready")
    cancel = receive()
    assert cancel["method"] == "session/cancel"
    with open(marker, "w") as file:
        file.write("cancelled")
    result(first, {"stopReason": "cancelled"})
    sys.stdin.read()
    sys.exit()
if mode in ("permission", "cancel-permission", "sparse-permission"):
    permission(mode == "sparse-permission")
    selected = receive()
    if mode == "permission":
        assert selected == {
            "jsonrpc": "2.0",
            "id": "approval",
            "result": {"outcome": {"outcome": "selected", "optionId": "yes"}},
        }
    elif mode == "sparse-permission":
        assert selected["result"]["outcome"] == {"outcome": "selected", "optionId": "no"}
    else:
        assert selected["id"] == "approval"
        assert selected["result"]["outcome"] == {"outcome": "cancelled"}
        assert receive()["method"] == "session/cancel"
if mode in ("cancel", "cancel-timeout"):
    delta("ignored other session", "other")
    delta("ready")
    cancel = receive()
    assert cancel["method"] == "session/cancel"
    assert cancel["params"] == {"sessionId": "main"}
    delta("late")
    if mode == "cancel-timeout":
        sys.stdin.read()
        sys.exit()
elif mode != "cancel-permission":
    delta("um")
result(first, {"stopReason": "cancelled" if mode.startswith("cancel") else "end_turn"})

if mode in ("stream", "cancel"):
    second = receive()
    assert second["method"] == "session/prompt"
    assert second["params"] == {
        "sessionId": "main",
        "prompt": [{"type": "text", "text": "segundo"}],
    }
    delta("dois")
    result(second, {"stopReason": "end_turn"})

sys.stdin.read()
