"""Offline CLI peers for the Kivio chat-to-schedule integration test."""
import json
import os
import pathlib
import sys


def schedule(server, request, connect_mcp):
    assert "Schedule a daily news brief" in json.dumps(request)
    headers = server["headers"]
    if isinstance(headers, dict):
        headers = [{"name": k, "value": v} for k, v in headers.items()]
    rpc = connect_mcp({"url": server["url"], "headers": headers})
    listed = rpc("tools/list", {})["result"]["tools"]
    assert any(t["name"] == "tool_search" and "schedule" in t["description"] for t in listed)
    search = rpc("tools/call", {"name": "tool_search", "arguments": {"query": "schedule"}})["result"]
    assert search["structuredContent"]["tools"][0]["name"] == "schedule"
    args = {"action": "create", "name": "Daily news", "prompt": "Collect the news", "schedule": {"kind": "daily"}}
    result = rpc("tools/call", {"name": "tool_call", "arguments": {"name": "schedule", "arguments": args}})["result"]
    assert not result["isError"] and result["structuredContent"]["created"]["nextRunAt"]


def emit(frame):
    print(json.dumps(frame), flush=True)


def run(root, connect_mcp, send):
    if "plugin" in sys.argv and "add" in sys.argv:
        home = pathlib.Path(os.environ["DSH_HOME"])
        assert home == root / "dsh-home"
        profile = home / "profiles/kivio"
        (profile / "package.json").write_text("{}")
        presets = profile / "node_modules/@deepseek-ai/dsh-web-app/presets"
        presets.mkdir(parents=True, exist_ok=True)
        for preset in ["standard", "ptc", "minimal", "cordis"]:
            (presets / (preset + ".patch.yml")).write_text("insert: []")
        return

    native = "fixture-native"
    server = None
    for line in sys.stdin:
        request = json.loads(line)
        method, rid = request.get("method"), request.get("id")
        params = request.get("params", {})
        if "--mcp-config" in sys.argv and request.get("type") == "user":
            path = pathlib.Path(sys.argv[sys.argv.index("--mcp-config") + 1])
            schedule(json.loads(path.read_text())["mcpServers"]["Kivio-server"], request, connect_mcp)
            emit(dict(type="assistant", message=dict(id="news", role="assistant", content=[dict(type="text", text="Scheduled")])))
            emit(dict(type="result", subtype="success", result="Scheduled", is_error=False, user_message_uuid=request.get("uuid")))
        elif os.getenv("KIVIO_MCP_URL") and request.get("type"):
            command = request["type"]
            if command == "prompt":
                assert "--extension" in sys.argv
                schedule(dict(url=os.environ["KIVIO_MCP_URL"], headers=dict(Authorization=os.environ["KIVIO_MCP_AUTHORIZATION"])), request, connect_mcp)
            emit(dict(type="response", id=rid, command=command, success=True, data={}))
            if command == "prompt":
                emit(dict(type="message_update", assistantMessageEvent=dict(type="text_delta", delta="Scheduled")))
                emit(dict(type="agent_end", messages=[dict(role="assistant", content=[dict(type="text", text="Scheduled")])]))
                emit(dict(type="agent_settled"))
        elif method == "windowsSandbox/readiness":
            send(dict(id=rid, result=dict(status="ready")))
        elif method in ("thread/start", "thread/resume"):
            config = params["config"]["mcp_servers.Kivio-server"]
            server = dict(url=config["url"], headers=config["http_headers"])
            send(dict(id=rid, result=dict(thread=dict(id=native), model="fixture-model", sandbox=dict(type="dangerFullAccess"))))
        elif method == "turn/start":
            schedule(server, request, connect_mcp)
            turn = dict(id="news", status="completed")
            send(dict(id=rid, result=dict(turn=turn)))
            send(dict(method="item/agentMessage/delta", params=dict(threadId=native, turnId="news", itemId="answer", delta="Scheduled")))
            send(dict(method="turn/completed", params=dict(threadId=native, turn=turn)))
        elif method == "initialize" and "kivioMcp" in params:
            server = params["kivioMcp"]
            assert server["serverName"] == "Kivio-server" and "tool_call" in params["kivioMcpTools"]
            send(dict(id=rid, result=dict(serverInfo=dict(name="kivio-dsh-sdk-runtime"), capabilities=dict(resume=True, cancel=True))))
        elif method == "session/open":
            native = params["sessionId"]
            send(dict(id=rid, result=dict(sessionId=native, resumed=False)))
        elif method == "initialize":
            send(dict(id=rid, result=dict(protocolVersion=1, agentCapabilities=dict(loadSession=True, mcpCapabilities=dict(http=True)))))
        elif method in ("session/new", "session/load"):
            server = next(t for t in params["mcpServers"] if t["name"] == "Kivio-server")
            send(dict(id=rid, result=dict(sessionId=native, modes=dict(currentModeId="build", availableModes=[dict(id="build", name="Build")]))))
        elif method == "session/prompt":
            schedule(server, request, connect_mcp)
            if "contentBlocks" in params:
                send(dict(id=rid, result={}))
                for event in [
                    dict(type="turn/start", data={}),
                    dict(type="assistant/message", data=dict(message=dict(role="assistant", content=[dict(type="text", text="Scheduled")]))),
                    dict(type="turn/end", data=dict(reason=dict(kind="completed"))),
                ]:
                    send(dict(method="session.event", params=dict(sessionId=native, event=event)))
                send(dict(method="session.status", params=dict(sessionId=native, status="idle")))
            else:
                send(dict(method="session/update", params=dict(sessionId=native, update=dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="Scheduled")))))
                send(dict(id=rid, result=dict(stopReason="end_turn")))
        elif rid is not None:
            send(dict(id=rid, result={}))
