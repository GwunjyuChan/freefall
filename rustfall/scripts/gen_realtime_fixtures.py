"""Write realtime provider parity fixtures for Rustfall (crates/rustfall-live/).

tests/fixtures/realtime.json holds what the Python Live backends send and
read without a network: the Gemini Live WebSocket URL, setup message, usage
and server messages turned into events; the OpenAI Realtime and Qwen Omni
session updates, URLs, usage, events, and the image items (with deletes)
that a run of full screens and crops leaves in the conversation.

Run from the repo root after changing src/freefall/live/ or
src/freefall/providers/gemini_live.py:

    PYTHONPATH=src python3 rustfall/scripts/gen_realtime_fixtures.py
"""

import asyncio
import base64
import json
from pathlib import Path
from unittest.mock import AsyncMock

from freefall.live import TOOLS
from freefall.live.gemini import GeminiLiveBackend
from freefall.live.gemini import usage_from as gemini_usage
from freefall.live.openai import OpenAIRealtimeBackend
from freefall.live.openai import usage_from as openai_usage
from freefall.live.qwen import DEFAULT_BASE_URL as QWEN_BASE_URL
from freefall.live.qwen import QwenOmniBackend
from freefall.providers.base import ProviderError
from freefall.providers.gemini_live import LiveSessionConfig, build_setup_message, build_ws_url
from freefall.types import Frame

OUT = Path(__file__).resolve().parent.parent / "crates" / "rustfall-live" / "tests" / "fixtures" / "realtime.json"

AUDIO = base64.b64encode(bytes(range(16))).decode()


def event(e):
    out = {"kind": e.kind}
    if e.text:
        out["text"] = e.text
    if e.final:
        out["final"] = True
    if e.call_id:
        out["call_id"] = e.call_id
    if e.name:
        out["name"] = e.name
    if e.args:
        out["args"] = e.args
    if e.audio:
        out["audio"] = base64.b64encode(e.audio).decode()
    if e.active:
        out["active"] = True
    if e.usage is not None:
        out["usage"] = vars(e.usage)
    return out


class StubGemini:
    def __init__(self, msgs):
        self.msgs = list(msgs)

    async def recv_message(self):
        if not self.msgs:
            raise ProviderError("closed")
        return self.msgs.pop(0)


def gemini_events(msg):
    b = GeminiLiveBackend(api_key="k")
    b.session = StubGemini([msg])

    async def run():
        return [event(e) async for e in b.events()]

    got = asyncio.run(run())
    assert got[-2:] == [{"kind": "error", "text": "closed"}, {"kind": "closed"}], got
    return got[:-2]


def openai_events(ev):
    b = OpenAIRealtimeBackend(api_key="k")
    ws = AsyncMock()
    from websockets.exceptions import ConnectionClosed
    from websockets.frames import Close

    ws.recv.side_effect = [json.dumps(ev), ConnectionClosed(Close(1000, ""), None)]
    b._ws = ws

    async def run():
        return [event(e) async for e in b.events()]

    got = asyncio.run(run())
    assert got[-2:] == [{"kind": "error", "text": "closed (1000)"}, {"kind": "closed"}], got
    return got[:-2]


GEMINI_MESSAGES = [
    {"voiceActivity": {"type": "ACTIVITY_START"}},
    {"voiceActivity": {"type": "ACTIVITY_END"}},
    {"serverContent": {"inputTranscription": {"text": "search for Jev"}}},
    {"serverContent": {"inputTranscription": {"text": "open it", "finished": True}}},
    {"serverContent": {"inputTranscription": {"text": ""}}},
    {"toolCall": {"functionCalls": [{"id": "c1", "name": "act", "args": {"lines": ["press enter"]}}]}},
    {"toolCall": {"functionCalls": [{"id": 7, "name": "find"}, {"name": "say", "args": {"text": "hi"}}]}},
    {"toolCallCancellation": {"ids": ["c99", 5]}},
    {"tool_call_cancellation": {"ids": ["c3"]}},
    {"toolCallCancellation": {"ids": []}},
    {"serverContent": {"interrupted": True}},
    {
        "serverContent": {
            "modelTurn": {
                "parts": [
                    {"text": "thinking", "thought": True},
                    {"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": AUDIO}},
                    {"text": "Done."},
                    "junk",
                ]
            }
        }
    },
    {"serverContent": {"outputTranscription": {"text": "Done."}, "turnComplete": True}},
    {"serverContent": {"turnComplete": True, "interactionStatus": "IN_PROGRESS"}},
    {"serverContent": {"turnComplete": True, "interactionStatus": "IDLE"}},
    {"error": {"status": "RESOURCE_EXHAUSTED", "code": 429}},
    {"error": {"code": 400}},
    {"error": {}},
    {"usageMetadata": {"promptTokenCount": 10, "responseTokenCount": 2}},
    {
        "usageMetadata": {
            "promptTokenCount": 120,
            "promptTokensDetails": [
                {"modality": "AUDIO", "tokenCount": 50},
                {"modality": "IMAGE", "tokenCount": 30},
                {"modality": "VIDEO", "tokenCount": 10},
                {"modality": "TEXT", "tokenCount": 30},
            ],
            "responseTokensDetails": [{"modality": "AUDIO", "tokenCount": 9}, {"modality": "TEXT", "tokenCount": 4}],
            "thoughtsTokenCount": 3,
        },
        "serverContent": {"outputTranscription": {"text": "ok"}},
    },
    {"sessionResumptionUpdate": {"newHandle": "h1", "resumable": True}},
    {"goAway": {"timeLeft": "10s"}},
    {"setupComplete": {}},
]

OPENAI_EVENTS = [
    {"type": "response.output_text.delta", "delta": "Do"},
    {"type": "response.output_audio_transcript.delta", "delta": "ne."},
    {"type": "response.output_audio.delta", "delta": AUDIO},
    {"type": "conversation.item.input_audio_transcription.delta", "delta": "search"},
    {"type": "conversation.item.input_audio_transcription.completed", "transcript": "search for Jev"},
    {"type": "input_audio_buffer.speech_started"},
    {"type": "input_audio_buffer.speech_stopped"},
    {"type": "response.function_call_arguments.done", "call_id": "c1", "name": "act", "arguments": '{"lines": ["x"]}'},
    {"type": "response.function_call_arguments.done", "call_id": "c2", "name": "find", "arguments": "{not json"},
    {"type": "response.function_call_arguments.done", "call_id": "c3", "name": "check"},
    {"type": "response.done", "response": {"status": "completed"}},
    {"type": "response.done", "response": {"status": "cancelled", "usage": {"input_tokens": 9, "output_tokens": 2}}},
    {
        "type": "response.done",
        "response": {
            "status": "completed",
            "usage": {
                "input_tokens": 100,
                "input_token_details": {"text_tokens": 20, "audio_tokens": 50, "image_tokens": 30},
                "output_token_details": {"text_tokens": 4, "audio_tokens": 8},
            },
        },
    },
    {"type": "error", "error": {"code": "invalid_value", "message": "bad"}},
    {"type": "error", "error": {"message": "bad"}},
    {"type": "error", "error": {}},
    {"type": "session.updated"},
]

GEMINI_USAGE = [
    {},
    {"promptTokenCount": 7},
    {"promptTokenCount": 7, "promptTokensDetails": [], "responseTokenCount": 3, "thoughtsTokenCount": 2},
    {"promptTokensDetails": [{"modality": "AUDIO", "tokenCount": 5}, {"tokenCount": 2}]},
]

OPENAI_USAGE = [
    {},
    {"input_tokens": 9, "output_tokens": 2},
    {"input_tokens": 9, "input_token_details": {"audio_tokens": 4}, "output_tokens": 2},
]


def setups():
    cases = []
    base = dict(input_audio_transcription=True, silence_duration_ms=300, media_resolution="MEDIA_RESOLUTION_LOW")
    for name, kw, system, tools, max_tokens, handle in [
        ("live", base, "sys", TOOLS, None, None),
        ("resumed", base, "sys", TOOLS, None, "h1"),
        ("default", {}, "", [], None, None),
        (
            "everything",
            dict(
                base,
                thinking_level="high",
                proactive_video=True,
                disable_automatic_vad=True,
                prefix_padding_ms=20,
                turn_coverage="TURN_INCLUDES_ALL_INPUT",
                compression_trigger_tokens=25000,
                compression_target_tokens=12000,
            ),
            "sys",
            TOOLS,
            256,
            "h2",
        ),
        ("minimal", dict(enable_context_compression=False, enable_session_resumption=False), "s", TOOLS[:1], 0, "h"),
    ]:
        cfg = LiveSessionConfig(**kw)
        cases.append(
            {
                "name": name,
                "config": kw,
                "system": system,
                "tools": [t.name for t in tools],
                "max_tokens": max_tokens,
                "handle": handle,
                "setup": build_setup_message(
                    "gemini-4-live",
                    cfg,
                    system_instruction=system,
                    tools=tools,
                    max_tokens=max_tokens,
                    resumption_handle=handle,
                ),
            }
        )
    return cases


def image_runs():
    """Full screens (F) and crops (C) sent in a row, per kept-image limit."""
    runs = []
    for keep, pattern in [(2, "FCFFC"), (1, "FCF"), (3, "FCCCFCF"), (2, "CFCCF")]:
        b = OpenAIRealtimeBackend(api_key="k")
        b.keep_images = keep
        b.prefers_crops = True
        b._ws = AsyncMock()
        sent = []
        for i, kind in enumerate(pattern):
            meta = {"crop": [8, 8, 16, 16]} if kind == "C" else {}
            note = "update" if kind == "C" else ""
            frame = Frame(bytes([i]), 16, 16, float(i), seq=i, meta=meta)
            sent.append(asyncio.run(b.send_frame(frame, note)))
        msgs = [json.loads(c.args[0]) for c in b._ws.send.await_args_list]
        runs.append({"keep": keep, "pattern": pattern, "sent": sent, "messages": msgs})
    return runs


def main():
    oa = OpenAIRealtimeBackend(api_key="k", base_url="https://api.openai.com/v1/")
    qw = QwenOmniBackend("qwen3.8-omni-flash-realtime", api_key="k", base_url=QWEN_BASE_URL)
    out = {
        "gemini": {
            "ws_url": {
                u: build_ws_url(u)
                for u in [
                    "https://generativelanguage.googleapis.com/v1beta",
                    "https://generativelanguage.googleapis.com/v1alpha/",
                    "https://example.com",
                    "http://127.0.0.1:9/v1",
                    "https://proxy.example.com/gemini/v1",
                    "wss://example.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent",
                    "",
                ]
            },
            "setup": setups(),
            "usage": [{"meta": m, "usage": vars(gemini_usage(m))} for m in GEMINI_USAGE],
            "events": [{"message": m, "events": gemini_events(m)} for m in GEMINI_MESSAGES],
        },
        "openai": {
            "url": oa.url(),
            "qwen_url": qw.url(),
            "session_update": oa.session_update("sys", TOOLS),
            "session_update_speak": OpenAIRealtimeBackend(
                api_key="k", silence_ms=500, speak=True, transcribe=None
            ).session_update("sys", []),
            "qwen_session_update": qw.session_update("sys", TOOLS),
            "qwen_session_update_bare": QwenOmniBackend(api_key="k", speak=True).session_update("s", []),
            "usage": [{"usage_in": u, "usage": vars(openai_usage(u))} for u in OPENAI_USAGE],
            "events": [{"event": e, "events": openai_events(e)} for e in OPENAI_EVENTS],
            "images": image_runs(),
        },
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(out, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
