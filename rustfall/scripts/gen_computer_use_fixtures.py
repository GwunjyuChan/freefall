"""Write the Gemini Computer Use parity fixtures for Rustfall
(crates/rustfall-llm/tests/fixtures/computer_use.json): what the Python
brain's providers/gemini_computer_use.py turns each action into (on a Mac
and on Windows), the request body it sends, and the lines a whole streamed
reply becomes.

Run from the repo root after changing gemini_computer_use.py:
    .venv/bin/python rustfall/scripts/gen_computer_use_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path

from freefall.providers import gemini_computer_use as cu
from freefall.providers.base import Frame, Message, ProviderError

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-llm" / "tests" / "fixtures" / "computer_use.json"

XY = {"x": 500, "y": 250}
ACTIONS = [
    ("click", {"x": 500, "y": 250, "intent": "Click search"}),
    ("click_at", {"x": 0, "y": 999}),
    ("click", {"x": -25, "y": 1500}),
    ("click", {"x": 499.9, "y": 0.4}),
    ("click", {"x": True, "y": 3}),
    ("click", {"x": "500", "y": 3}),
    ("click", {"x": None, "y": 3}),
    ("click", {"intent": "Missing coordinates"}),
    ("click", {"intent": "   "}),
    ("  CLICK ", XY),
    ("double_click", {"x": 100, "y": 200}),
    ("triple_click", {"x": 100, "y": 200}),
    ("right_click", {"x": 250, "y": 500}),
    ("middle_click", {"x": 250, "y": 500}),
    ("move", {"x": 750, "y": 125}),
    ("hover_at", {"x": 750, "y": 125}),
    ("hover_at", {"x": 750}),
    ("drag_and_drop", {"start_x": 100, "start_y": 200, "end_x": 500, "end_y": 600}),
    ("drag_and_drop", {"x": 100, "y": 200, "destination_x": 500, "destination_y": 600}),
    ("drag_and_drop", {"x": 100, "y": 200}),
    ("scroll", {"x": 500, "y": 500, "direction": "down", "magnitude_in_pixels": 300}),
    ("scroll", {"x": 500, "y": 500, "direction": "up", "magnitude_in_pixels": 250}),
    ("scroll", {"x": 500, "y": 500, "direction": "right", "magnitude_in_pixels": 250}),
    ("scroll", {"x": 500, "y": 500, "direction": "left", "magnitude_in_pixels": 250}),
    ("scroll", {"x": 500, "y": 500, "direction": " Down ", "magnitude": -2000}),
    ("scroll", {"x": 500, "y": 500, "direction": "down", "magnitude": 0.5}),
    ("scroll", {"x": 500, "y": 500, "direction": "down", "magnitude": 1.875}),
    ("scroll", {"x": 500, "y": 500, "direction": "down", "magnitude": "lots"}),
    ("scroll", {"x": 500, "y": 500, "direction": "down", "magnitude": [1, 2.5]}),
    ("scroll", {"x": 500, "y": 500, "direction": "diagonal"}),
    ("scroll", {"x": 500, "y": 500, "direction": 5}),
    ("scroll", {"x": 500, "y": 500, "direction": None}),
    ("scroll", {"direction": "down"}),
    ("scroll_at", {"x": "bad", "y": 1, "direction": "down"}),
    ("scroll_document", {"direction": "down", "magnitude": 500}),
    ("scroll_document", {"x": 10, "direction": "up"}),
    ("type", {"text": 'hello "world"', "press_enter": True}),
    ("type", {"text": "a\\b\r\nc\td\re"}),
    ("type_text_at", {"x": 500, "y": 100, "text": "Freefall", "clear_before_typing": True}),
    ("type_text_at", {"x": 500, "y": None, "text": "x"}),
    ("type", {"text": "é" * 4100}),
    ("type", {"text": ""}),
    ("type", {"text": 5, "press_enter": 0}),
    ("press_key", {"key": "Enter"}),
    ("press_key", {"key": "BackSpace"}),
    ("press_key", {"key": "Delete"}),
    ("press_key", {"key": "ArrowUp"}),
    ("press_key", {"key": " "}),
    ("press_key", {"key": "  "}),
    ("press_key", {"key": "HyperKey999"}),
    ("press_key", {"key": 7}),
    ("press_key", {}),
    ("press_key", {"key": "Prior"}),
    ("press_key", {"key": "audio_mute"}),
    ("hotkey", {"keys": ["Meta", "Shift", "t"]}),
    ("key_combination", {"keys": "Control_L+c"}),
    ("key_combination", {"keys": "+"}),
    ("hotkey", {"keys": ["cmd", "NotARealKey"]}),
    ("hotkey", {"keys": ["cmd", 1]}),
    ("hotkey", {"keys": {"a": 1}}),
    ("hotkey", {}),
    ("key_down", {"key": "Shift_L"}),
    ("key_up", {"key": "Shift_L"}),
    ("key_up", {"key": None}),
    ("wait", {"seconds": 1.5}),
    ("wait", {"seconds": 99}),
    ("wait", {"seconds": -3}),
    ("wait", {"seconds": 0.0025}),
    ("wait", {"seconds": 0.0015}),
    ("wait", {"seconds": "2"}),
    ("wait", {"seconds": False}),
    ("wait", {}),
    ("wait_5_seconds", {}),
    ("mouse_down", {"x": 100, "y": 100, "button": "Right"}),
    ("mouse_down", {"button": "side"}),
    ("mouse_up", {"x": 100}),
    ("mouse_up", {}),
    ("take_screenshot", {"intent": "Refresh view"}),
    ("navigate", {"url": "https://example.com"}),
    ("navigate", {"url": 5}),
    ("go_back", {}),
    ("open_app", {"app_name": "Safari"}),
    ("long_press", {"x": 200, "y": 300, "seconds": 2}),
    ("long_press", {}),
    ("completely_unknown_future_action", {"foo": "bar", "intent": "  Try   new\nthing "}),
    ("", {}),
    ("click", None),
    ("click", [1, 2]),
    ("click", {**XY, "safety_decision": {"decision": "blocked", "explanation": "Disallowed site"}}),
    ("click", {**XY, "safety_decision": {"decision": " BLOCKED ", "explanation": None}}),
    ("click", {**XY, "safety_decision": {"decision": "require_confirmation", "explanation": "Sends payment"}}),
    ("click", {**XY, "safety_decision": {"decision": "allowed"}}),
    ("click", {**XY, "safety_decision": "blocked"}),
    ("click", {**XY, "safety_decision": {"decision": 3}}),
]
SIZES = [(1280, 800), (1440, 900), (1, 1)]


def action_cases():
    out = []
    saved = sys.platform
    try:
        for platform in ("darwin", "win32"):
            sys.platform = platform
            for name, args in ACTIONS:
                for w, h in SIZES if name in ("click", "scroll") else SIZES[:1]:
                    for confirm in (True, False) if args and "safety_decision" in args else (True,):
                        lines = cu.action_to_lines(name, args, width=w, height=h, require_confirmation_blocks=confirm)
                        out.append(
                            {
                                "windows": platform == "win32",
                                "name": name,
                                "args": args,
                                "width": w,
                                "height": h,
                                "confirm": confirm,
                                "lines": lines,
                            }
                        )
    finally:
        sys.platform = saved
    return out


FRAME_A = Frame(b"\xff\xd8a", 1440, 900, 0.0)
FRAME_B = Frame(b"\xff\xd8b", 320, 200, 0.0)


def payload_cases():
    cases = [
        ([Message("system", "S1"), Message("system", ""), Message("user", "U"), Message("assistant", "A")], []),
        ([Message("user", "look")], [FRAME_A]),
        ([Message("user", "a"), Message("assistant", "b")], [FRAME_A, FRAME_B]),
        ([Message("system", "only system")], [FRAME_B]),
        ([], []),
        ([Message("user", "")], []),
    ]
    out = []
    for msgs, images in cases:
        for level in (None, "minimal"):
            out.append(
                {
                    "messages": [{"role": m.role, "content": m.content} for m in msgs],
                    "images": [{"mime": f.mime, "b64": f.b64(), "width": f.width, "height": f.height} for f in images],
                    "thinking_level": level,
                    "payload": cu.build_payload(msgs, images, max_tokens=321, thinking_level=level),
                }
            )
    return out


def fc(name, **args):
    return {"functionCall": {"name": name, "args": args}}


def ev(*parts, usage=None):
    out = {"candidates": [{"content": {"parts": list(parts)}}]}
    if usage:
        out["usageMetadata"] = usage
    return out


STREAMS = [
    ("actions", [ev(fc("click", x=500, y=500)), ev(fc("type_text_at", x=10, y=10, text="hi", press_enter=True))]),
    (
        "text then action",
        [ev({"text": "I will "}), ev({"text": "click it"}, fc("click_at", x=1, y=1)), ev({"text": "done\n"})],
    ),
    ("text at the end", [ev({"text": "  first part "}), ev({"text": "second\tpart"})]),
    ("thoughts skipped", [ev({"text": "secret", "thought": True}, fc("wait_5_seconds"))]),
    ("snake case call", [ev({"function_call": {"name": "press_key", "args": {"key": "Enter"}}})]),
    ("empty call is text", [ev({"functionCall": {}, "text": "x\n"})]),
    ("usage", [ev(fc("click", x=1, y=1), usage={"promptTokenCount": 12, "candidatesTokenCount": 3})]),
    ("error event", [ev(fc("click", x=1, y=1)), {"error": {"code": 429, "status": "RESOURCE_EXHAUSTED"}}]),
    ("error with code only", [{"error": {"code": 500}}]),
    ("no candidates", [{"candidates": []}, {}]),
    ("unknown action", [ev(fc("navigate", url="https://example.com"))]),
]


async def collect(p, images, chunks):
    async for c in p.stream([Message("user", "go")], images=images):
        chunks.append(c)


def stream_cases():
    out = []
    for name, events in STREAMS:
        for images in ([FRAME_A], []):

            async def fake_sse(url, *, headers, payload, timing, base_url, evs=events):
                for e in evs:
                    yield e

            saved = cu.sse_json
            cu.sse_json = fake_sse
            p = cu.GeminiComputerUseProvider("gemini-4-neon", api_key="k-test")
            chunks, error = [], None
            try:
                asyncio.run(collect(p, images, chunks))
            except ProviderError as exc:
                error = str(exc)
            finally:
                cu.sse_json = saved
            out.append({"name": name, "events": events, "with_image": bool(images), "chunks": chunks, "error": error})
    return out


def main() -> None:
    data = {
        "default_model": cu.DEFAULT_MODEL,
        "actions": action_cases(),
        "payloads": payload_cases(),
        "streams": stream_cases(),
        "frame": {"width": FRAME_A.width, "height": FRAME_A.height},
    }
    OUT.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
