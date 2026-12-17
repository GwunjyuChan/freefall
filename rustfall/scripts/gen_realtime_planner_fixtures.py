"""Write the realtime-planner parity fixtures for Rustfall
(crates/rustfall-llm/tests/fixtures/realtime_planner.json): what the Python
brain's providers/openai_realtime.py and providers/gemini_live.py send over
their WebSockets when they plan one turn, and the text or the error each
scripted server reply becomes.

The WebSocket is a fake: each connection replays scripted server messages.
A message is handed out once the client has sent `after` messages on that
connection, so a real server can replay the same script. A connection with
`close` ends with that close frame.

Run from the repo root after changing those providers:
    .venv/bin/python rustfall/scripts/gen_realtime_planner_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

from websockets.exceptions import ConnectionClosed
from websockets.frames import Close

from freefall.providers import gemini_live, openai_realtime
from freefall.providers.base import Frame, Message, ProviderError

OUT = (
    Path(__file__).resolve().parent.parent / "crates" / "rustfall-llm" / "tests" / "fixtures" / "realtime_planner.json"
)

KEY = "test-key"
FRAME_A = Frame(b"\xff\xd8a", 1440, 900, 0.0)
FRAME_B = Frame(b"\xff\xd8b", 320, 200, 0.0)


class FakeSocket:
    def __init__(self, conn: dict) -> None:
        self.conn = conn
        self.sent: list = []
        self.next = 0

    async def send(self, text: str) -> None:
        self.sent.append(json.loads(text))

    async def recv(self) -> str:
        msgs = self.conn["messages"]
        if self.next < len(msgs):
            m = msgs[self.next]
            self.next += 1
            m["after"] = len(self.sent)
            return json.dumps(m["message"])
        close = self.conn.get("close")
        if close is None:
            raise AssertionError("script ran out")
        close["after"] = len(self.sent)
        raise ConnectionClosed(Close(close["code"], close["reason"]), None)


class FakeConnect:
    """Stands in for websockets' `connect` in a provider module."""

    def __init__(self, script: list) -> None:
        self.script = script
        self.opened: list = []

    def __call__(self, url, **kwargs):
        fake = self

        class Ctx:
            async def __aenter__(self):
                conn = fake.script[len(fake.opened)]
                sock = FakeSocket(conn)
                fake.opened.append(
                    {"url": url, "headers": dict(kwargs.get("additional_headers") or {}), "socket": sock}
                )
                return sock

            async def __aexit__(self, *exc):
                return None

        return Ctx()


def conn(messages, close=None):
    return {"messages": [{"message": m} for m in messages], "close": close}


async def run(module, provider, messages, images, max_tokens, script):
    fake = FakeConnect(script)
    module.connect = fake
    out: list[str] = []
    error = None
    try:
        async for chunk in provider.stream(messages, images=images, max_tokens=max_tokens):
            out.append(chunk)
    except ProviderError as exc:
        error = str(exc)
    return {
        "connections": [
            {
                "url": o["url"],
                "headers": o["headers"],
                "sent": o["socket"].sent,
                "messages": c["messages"],
                "close": c["close"],
            }
            for o, c in zip(fake.opened, script)
        ],
        "out": out,
        "error": error,
    }


def frames(images):
    return [{"jpeg": list(f.jpeg), "width": f.width, "height": f.height} for f in images]


def msgs(messages):
    return [{"role": m.role, "content": m.content} for m in messages]


CHAT = [
    Message("system", "You plan clicks."),
    Message("system", "Second rule."),
    Message("user", "open notes"),
    Message("assistant", "CLICK 10 20"),
    Message("user", "now type hi"),
]

OPENAI_CASES = [
    (
        "text",
        CHAT,
        [FRAME_A, FRAME_B],
        300,
        "https://api.openai.com/v1/",
        [
            conn(
                [
                    {"type": "session.created"},
                    {"type": "response.output_text.delta", "delta": "CLICK "},
                    {"type": "response.output_text.delta", "delta": ""},
                    {"type": "response.output_text.delta", "delta": "5 6\nDONE"},
                    {"type": "response.done", "response": {"status": "completed"}},
                ]
            )
        ],
    ),
    (
        "no system, local http",
        [Message("user", "hi")],
        [],
        50,
        "http://127.0.0.1:9/v1",
        [conn([{"type": "response.done", "response": {"status": "completed"}}])],
    ),
    (
        "error",
        [Message("user", "hi")],
        [FRAME_A],
        800,
        "https://api.openai.com/v1",
        [conn([{"type": "error", "error": {"code": "rate_limit_exceeded", "message": "slow down"}}])],
    ),
    (
        "error without code",
        [Message("user", "hi")],
        [],
        800,
        "https://api.openai.com/v1",
        [conn([{"type": "error", "error": {}}])],
    ),
    (
        "incomplete",
        [Message("user", "hi")],
        [],
        800,
        "https://api.openai.com/v1",
        [
            conn(
                [
                    {"type": "response.output_text.delta", "delta": "CLI"},
                    {"type": "response.done", "response": {"status": "incomplete"}},
                ]
            )
        ],
    ),
]

DONE = {"serverContent": {"turnComplete": True}}
SETUP = {"setupComplete": {}}
HANDLE = {"sessionResumptionUpdate": {"resumable": True, "newHandle": "h-1"}}

# (name, turns): every turn runs on the same provider, so a handle carries over.
GEMINI_CASES = [
    (
        "turn and resume",
        [
            (
                CHAT,
                [FRAME_A, FRAME_B],
                400,
                [
                    conn(
                        [
                            SETUP,
                            HANDLE,
                            {
                                "serverContent": {
                                    "modelTurn": {
                                        "parts": [
                                            {"text": "hidden", "thought": True},
                                            {"text": "CLICK 500 "},
                                            "junk",
                                            {"inlineData": {"data": "AAAA"}},
                                        ]
                                    }
                                }
                            },
                            {"serverContent": {"outputTranscription": {"text": "250"}}},
                            {"usageMetadata": {"promptTokenCount": 12, "responseTokenCount": 3}},
                            {"serverContent": {"turnComplete": True, "interactionStatus": "IN_PROGRESS"}},
                            {"serverContent": {"output_transcription": {"text": "\nDONE"}}},
                            DONE,
                        ]
                    )
                ],
            ),
            ([Message("system", "rules"), Message("user", "again")], [], 0, [conn([SETUP, DONE])]),
        ],
    ),
    (
        "only system",
        [
            ([Message("system", "rules")], [FRAME_B], 800, [conn([SETUP, {"serverContent": {"interrupted": True}}])]),
        ],
    ),
    (
        "setup error",
        [
            ([Message("user", "hi")], [], 800, [conn([{"error": {"status": "PERMISSION_DENIED"}}])]),
        ],
    ),
    (
        "turn error",
        [
            ([Message("user", "hi")], [], 800, [conn([SETUP, {"error": {"code": 429}}])]),
        ],
    ),
    (
        "closed without a handle",
        [
            ([Message("user", "hi")], [], 800, [conn([SETUP], {"code": 1011, "reason": " overloaded "})]),
        ],
    ),
    (
        "closed during setup",
        [
            ([Message("user", "hi")], [], 800, [conn([], {"code": 1008, "reason": ""})]),
        ],
    ),
    (
        "dropped and resumed",
        [
            (
                [Message("user", "hi")],
                [FRAME_A],
                800,
                [
                    conn(
                        [SETUP, HANDLE, {"serverContent": {"modelTurn": {"parts": [{"text": "CLICK"}]}}}],
                        {"code": 1001, "reason": "going away"},
                    ),
                    conn([SETUP, {"serverContent": {"modelTurn": {"parts": [{"text": " 1 2"}]}}}, DONE]),
                ],
            ),
        ],
    ),
    (
        "goAway between messages",
        [
            (
                [Message("user", "hi")],
                [],
                800,
                [
                    conn([SETUP, HANDLE, {"goAway": {"timeLeft": "5s"}}]),
                    conn([SETUP, {"serverContent": {"outputTranscription": {"text": "ok"}}}, DONE]),
                ],
            ),
        ],
    ),
]


async def main() -> None:
    openai = []
    for name, messages, images, max_tokens, base_url, script in OPENAI_CASES:
        p = openai_realtime.OpenAIRealtime("gpt-realtime-2.1", api_key=KEY, base_url=base_url)
        res = await run(openai_realtime, p, messages, images, max_tokens, script)
        openai.append(
            {
                "name": name,
                "base_url": base_url,
                "messages": msgs(messages),
                "images": frames(images),
                "max_tokens": max_tokens,
                **res,
            }
        )
    gemini = []
    for name, turns in GEMINI_CASES:
        p = gemini_live.GeminiLiveProvider(
            "models/gemini-4-live", api_key=KEY, base_url="https://generativelanguage.googleapis.com/v1beta"
        )
        done = []
        for messages, images, max_tokens, script in turns:
            res = await run(gemini_live, p, messages, images, max_tokens, script)
            done.append({"messages": msgs(messages), "images": frames(images), "max_tokens": max_tokens, **res})
        gemini.append({"name": name, "turns": done})
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"key": KEY, "openai": openai, "gemini": gemini}, indent=1, ensure_ascii=False) + "\n")
    print(f"wrote {OUT.relative_to(Path.cwd()) if OUT.is_relative_to(Path.cwd()) else OUT}", file=sys.stderr)


if __name__ == "__main__":
    asyncio.run(main())
