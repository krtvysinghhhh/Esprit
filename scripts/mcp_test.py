"""Independent stdio integration test: python3 scripts/mcp_test.py PATH_TO_ESPRIT."""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

VERSION = "2026-07-28"
PREFIX = "io.modelcontextprotocol/"
META = {PREFIX + "protocolVersion": VERSION, PREFIX + "clientCapabilities": {}}
TOOLS = {
    "esprit_stats": {},
    "esprit_search": {"query": "probe_marker", "limit": 1, "offset": 0},
    "esprit_memory_search": {"text": "probe_marker"},
    "esprit_context": {"question": "probe_marker"},
    "esprit_symbols": {},
    "esprit_definition": {"name": "probe_marker"},
    "esprit_references": {"name": "probe_marker"},
    "esprit_graph": {},
    "esprit_outline": {},
    "esprit_architecture": {},
}


def request(rid, method, meta=META, **params):
    if meta is not None:
        params["_meta"] = meta
    return {"jsonrpc": "2.0", "id": rid, "method": method, "params": params}


def exercise(binary, cwd, env):
    def run(*args, frames=None):
        data = None
        if frames is not None:
            data = "".join(
                (f if isinstance(f, str) else json.dumps(f)) + "\n" for f in frames
            )
        return subprocess.run(
            [binary, *args],
            cwd=cwd,
            env=env,
            input=data,
            text=True,
            stdout=subprocess.PIPE,
            check=True,
            timeout=30,
        ).stdout

    def exchange(frames):
        lines = run("mcp", "serve", frames=frames).splitlines()
        replies = [json.loads(line) for line in lines]
        expected = [
            f["id"] if isinstance(f, dict) else None
            for f in frames
            if not isinstance(f, dict) or "id" in f
        ]
        assert [r.get("id") for r in replies] == expected, replies
        assert all(r["jsonrpc"] == "2.0" for r in replies)
        return {r.get("id"): r for r in replies}

    source = cwd / "sample.rs"
    original = "pub fn probe_marker() {}\nfn caller() { probe_marker(); }\n"
    source.write_text(original, encoding="utf-8")
    run("index", ".")
    frames = [
        request("inline", "ping"),
        request(1, "server/discover"),
        request(2, "tools/list"),
        request(3, "ping", None),
        request(4, "ping", {PREFIX + "protocolVersion": VERSION}),
        request(5, "ping", {**META, PREFIX + "protocolVersion": "2099-01-01"}),
        request(6, "unknown"),
        request(7, "tools/call", name="esprit_execute", arguments={}),
        request(
            8, "tools/call", name="esprit_search", arguments={"query": "x", "limit": -1}
        ),
        request(9, "tools/call", name="esprit_stats", arguments={"path": ".."}),
        {
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 0},
        },
        "{",
        *[
            request(name, "tools/call", name=name, arguments=args)
            for name, args in TOOLS.items()
        ],
    ]
    replies = exchange(frames)
    for reply in replies.values():
        if "result" in reply:
            result = reply["result"]
            assert result["resultType"] == "complete"
            assert result["_meta"][PREFIX + "serverInfo"]["name"]
    assert "result" in replies["inline"]
    assert VERSION in replies[1]["result"]["supportedVersions"]
    tools = replies[2]["result"]["tools"]
    assert {t["name"] for t in tools} == set(TOOLS)
    assert all(
        t["annotations"]["readOnlyHint"]
        and not t["inputSchema"]["additionalProperties"]
        for t in tools
    )
    for rid, code in [
        (3, -32602),
        (4, -32602),
        (5, -32022),
        (6, -32601),
        (7, -32602),
        (None, -32700),
    ]:
        assert replies[rid]["error"]["code"] == code, replies[rid]
    assert VERSION in replies[5]["error"]["data"]["supported"]
    for rid in (8, 9):
        assert replies[rid]["result"]["isError"]
    for name in TOOLS:
        result = replies[name]["result"]
        assert not result["isError"], (name, result)
        assert json.loads(result["content"][0]["text"]) == result["structuredContent"]
    hits = replies["esprit_search"]["result"]["structuredContent"]
    assert len(hits) == 1 and "probe_marker" in json.dumps(hits)
    assert replies["esprit_memory_search"]["result"]["structuredContent"] == []

    recovery = exchange(
        [
            " " * 70000 + json.dumps(request(99, "ping")),
            {"jsonrpc": "2.0", "id": 10},
            request(11, "ping"),
        ]
    )
    assert recovery[None]["error"]["code"] == -32700
    assert recovery[10]["error"]["code"] == -32600
    assert "result" in recovery[11]

    legacy = exchange(
        [
            request(
                1,
                "initialize",
                None,
                protocolVersion="2025-11-25",
                capabilities={},
                clientInfo={"name": "stdio-test", "version": "1"},
            ),
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            request(2, "tools/list", None),
            request(3, "tools/call", None, name="esprit_stats"),
            request(4, "ping", None),
        ]
    )
    assert legacy[1]["result"]["protocolVersion"] == "2025-11-25"
    assert legacy[2]["result"]["tools"] == tools
    assert not legacy[3]["result"]["isError"]
    assert legacy[4]["result"] == {}
    assert source.read_text(encoding="utf-8") == original


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        workspace = root / "workspace"
        workspace.mkdir()
        env = {k: os.environ[k] for k in ("PATH", "SystemRoot") if k in os.environ}
        env.update(HOME=str(root), ESPRIT_HOME=str(root / "state"))
        exercise(binary, workspace, env)
    print("MCP stdio checks passed")
