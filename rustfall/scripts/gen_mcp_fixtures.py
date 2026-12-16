"""Write the Python MCP server's tool list and tool results as fixtures for
Rustfall's parity tests (crates/rustfall-mcp/).

src/tools.json is the tool list `rustfall mcp` serves; tests/fixtures/mcp.json
holds tool calls against a scripted bridge: the control request each one
sends and the result the client reads.

Run from the repo root after changing src/freefall/mcp/:

    PYTHONPATH=src python3 rustfall/scripts/gen_mcp_fixtures.py
"""

import asyncio
import inspect
import json
from pathlib import Path

from mcp import types
from mcp.shared.version import SUPPORTED_PROTOCOL_VERSIONS

from freefall.mcp import build

CRATE = Path(__file__).resolve().parent.parent / "crates" / "rustfall-mcp"


class Scripted:
    """A bridge that records each request and answers with `reply`."""

    def __init__(self):
        self.calls = []
        self.reply = None

    async def call(self, op, **args):
        self.calls.append({"op": op, **args})
        if isinstance(self.reply, Exception):
            raise self.reply
        return json.loads(json.dumps(self.reply))

    async def close(self):
        pass


DECISION = {"name": "open", "kind": "choice", "instructions": "Which tab?", "options": ["a", "b"]}

# (tool, arguments, bridge reply or an error text, the result text is the same in Rust)
CASES = [
    ("freefall_observe", {}, {"jpeg": "/9j/AAAA", "seq": 7, "label": "Écoute ✓", "mode": "dry-run", "tasks": []}),
    (
        "freefall_observe",
        {},
        {"jpeg": "AA==", "seq": 1, "label": "x", "mode": "drive", "tasks": [{"id": 1, "f": 0.25, "n": None}]},
    ),
    ("freefall_run_task", {"text": "open notes"}, {"task_id": 3, "mode": "background"}),
    ("freefall_run_task", {"text": "t", "mode": "drive", "provider": "ollama:x"}, {"task_id": 4}),
    ("freefall_run_task", {"text": "t", "mode": None}, {"task_id": 5, "title": 'héllo\n"q"'}),
    ("freefall_task_status", {"id": 3}, {"id": 3, "state": "done", "notes": ["a", "b"], "x": {}, "y": []}),
    # pydantic's lax integers: numeric strings, whole floats and booleans.
    ("freefall_task_status", {"id": "12"}, {"id": 12}),
    ("freefall_task_status", {"id": 4.0}, {"id": 4}),
    ("freefall_task_status", {"id": True}, {"id": 1}),
    ("freefall_tasks", {}, [{"id": 1, "title": "a"}, {"id": 2, "title": "ñ", "f": 1.5}]),
    ("freefall_tasks", {}, []),
    ("freefall_act", {"lines": ["click 1 2", 'type "é"']}, ["ok: click 1 2", "denied: type"]),
    ("freefall_act", {"lines": []}, []),
    ("freefall_point", {"instruction": 'Click the "Apply" button \\ now'}, ["click 4 5 (Dexter)"]),
    ("freefall_decide", {"questions": [DECISION]}, [{"name": "open", "kind": "choice", "choice": "a"}]),
    (
        "freefall_decide",
        {"questions": [{"name": "p", "kind": "score", "instructions": "i", "levels": 3}]},
        [{"name": "p", "score": 1.0}],
    ),
    ("freefall_stop", {}, {"stopped": True}),
    ("freefall_set_mode", {"mode": "guide"}, {"mode": "guide"}),
    ("freefall_stop", {}, ValueError("busy, stop the active task first")),
    ("freefall_observe", {}, ValueError("no screen frame")),
    ("freefall_tasks", {}, ValueError("unknown op")),
    ("freefall_nope", {}, None),
]

# Refused before the bridge: only isError is compared (the texts are pydantic's).
INVALID = [
    ("freefall_run_task", {}),
    ("freefall_run_task", {"text": 3}),
    ("freefall_run_task", {"text": "t", "mode": "fast"}),
    ("freefall_task_status", {"id": "x"}),
    ("freefall_task_status", {"id": 4.5}),
    ("freefall_task_status", {"id": None}),
    ("freefall_act", {"lines": "click 1 2"}),
    ("freefall_act", {"lines": [1]}),
    ("freefall_point", {}),
    ("freefall_decide", {"questions": [{"name": "q", "kind": "maybe", "instructions": "i"}]}),
    ("freefall_decide", {"questions": [{"name": "q", "kind": "score", "instructions": "i", "levels": 1}]}),
    ("freefall_decide", {"questions": [{"name": "q", "kind": "score", "instructions": "i", "levels": 11}]}),
    ("freefall_decide", {"questions": [{"kind": "predicate", "instructions": "i"}]}),
    ("freefall_set_mode", {"mode": "fast"}),
    ("freefall_set_mode", {}),
]


def dump(result):
    return result.model_dump(mode="json", by_alias=True, exclude_none=True)


async def main():
    bridge = Scripted()
    server = build(bridge)
    handlers = server._mcp_server.request_handlers

    async def call(name, args):
        req = types.CallToolRequest(method="tools/call", params=types.CallToolRequestParams(name=name, arguments=args))
        return dump(await handlers[types.CallToolRequest](req))

    tools = dump(await handlers[types.ListToolsRequest](types.ListToolsRequest(method="tools/list")))["tools"]
    # Python 3.13 strips docstring indentation at compile time, older ones do
    # not: cleandoc gives every version the 3.13 text.
    for tool in tools:
        tool["description"] = inspect.cleandoc(tool["description"])
    (CRATE / "src" / "tools.json").write_text(json.dumps(tools, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    cases = []
    for name, args, reply in CASES:
        bridge.calls, bridge.reply = [], reply
        result = await call(name, args)
        cases.append({"tool": name, "arguments": args, "requests": bridge.calls, "result": result})
        if isinstance(reply, Exception):
            cases[-1]["error"] = str(reply)
        else:
            cases[-1]["reply"] = reply
    invalid = []
    for name, args in INVALID:
        bridge.calls, bridge.reply = [], {}
        result = await call(name, args)
        assert result["isError"] and not bridge.calls, (name, args)
        invalid.append({"tool": name, "arguments": args})
    opts = server._mcp_server.create_initialization_options()
    out = {
        "protocol_versions": list(SUPPORTED_PROTOCOL_VERSIONS),
        "latest_protocol_version": types.LATEST_PROTOCOL_VERSION,
        "capabilities": opts.capabilities.model_dump(mode="json", by_alias=True, exclude_none=True),
        "server_name": opts.server_name,
        "cases": cases,
        "invalid": invalid,
    }
    path = CRATE / "tests" / "fixtures" / "mcp.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    asyncio.run(main())
